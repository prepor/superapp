//! GPUI renderer for the live Agents chat UI bricks (`Brick::Conversation` and `Brick::Composer`):
//! - Monochrome Swiss-typographic transcript with full text selection
//! - Clickable inspectable panel context pills (live in composer + frozen on sent turns)
//! - Inline `+ Context` (`⌘P`) open-panel picker across all Loci
//! - Collapsible Thinking drawer, collapsible Tool Call cards, and prominent Allow / Refuse cards
//! - 1-click Claude 5.5 model selector (Opus 5.5 / Sonnet 5.5 / Haiku 5.5)

use gpui::{AnyElement, FontWeight, MouseButton, SharedString, div, prelude::*, px, relative};
use superapp_core::{
    AgentCallStatus, ComposerView, ConversationView, NavTarget, PanelApprovalCard, PanelId,
    ToolCallCardView, sanitize_single_line,
};

use crate::render_rich::{CopiedCodeBlock, render_rich_doc};
use crate::render_ui::BlockEvent;
use crate::selectable::{SelectableText, SharedSelection};
use crate::text_input::{EditableText, SharedCursor};
use crate::theme::{FONT_KEYCAP, FONT_MONO, Theme};

fn text_node(
    id: String,
    text: String,
    interactive: bool,
    selection: &SharedSelection,
    theme: &Theme,
) -> AnyElement {
    if interactive {
        SelectableText::new(id, text, selection.clone(), theme.text_selection_bg).into_any_element()
    } else {
        text.into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_conversation_brick<F>(
    panel_id: PanelId,
    bid: &str,
    conv: &ConversationView,
    panel_width_px: f32,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    copied_code_block: Option<&CopiedCodeBlock>,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let mut root = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(14.0));

    if conv.api_key_missing {
        let on_settings = on_event.clone();
        root = root.child(
            div()
                .w_full()
                .min_w_0()
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(theme.border)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .line_height(relative(1.45))
                        .text_color(theme.ink_secondary)
                        .child("Anthropic API key not configured. Add a key in Agent Settings (or set ANTHROPIC_API_KEY)."),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{bid}-open-settings")))
                        .flex_none()
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .bg(theme.ink)
                        .flex()
                        .items_center()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.ink_inverse)
                        .when(interactive, |d| {
                            d.cursor_pointer().hover(|s| s.opacity(0.82)).on_click(
                                move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_settings(
                                        BlockEvent::OpenLink {
                                            panel_id,
                                            target: NavTarget::new(
                                                "agent.settings",
                                                "anthropic",
                                                "Agent Settings",
                                            ),
                                        },
                                        window,
                                        cx,
                                    );
                                },
                            )
                        })
                        .child("Configure Key"),
                ),
        );
    }

    if conv.active_run_is_remote {
        let origin = conv
            .active_origin_device_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("another device");
        root = root.child(
            div()
                .w_full()
                .min_w_0()
                .px(px(11.0))
                .py(px(8.0))
                .rounded(px(7.0))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(theme.border)
                .font_family(FONT_MONO)
                .text_size(px(11.0))
                .text_color(theme.ink_secondary)
                .child(format!(
                    "Running on {origin} · Stop, Refuse, or Continue Here from the footer"
                )),
        );
    }

    if conv.sync_excluded {
        root = root.child(
            div()
                .w_full()
                .min_w_0()
                .px(px(11.0))
                .py(px(7.0))
                .rounded(px(7.0))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(theme.border_subtle)
                .font_family(FONT_MONO)
                .text_size(px(11.0))
                .text_color(theme.ink_muted)
                .child("Local only · not synced to other devices (use Share to Sync in footer to opt in)"),
        );
    }

    if conv.turns.is_empty() && conv.stream_tail.is_none() {
        root = root.child(
            div()
                .w_full()
                .py(px(28.0))
                .px(px(4.0))
                .text_size(px(13.5))
                .line_height(relative(1.55))
                .text_color(theme.ink_muted)
                .child(conv.empty_hint.clone()),
        );
    }

    for (t_idx, turn) in conv.turns.iter().enumerate() {
        let tid_key = format!("{bid}-t{t_idx}-{}", turn.id);
        if turn.is_user {
            let mut card = div()
                .w_full()
                .min_w_0()
                .p(px(12.0))
                .rounded(px(9.0))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(theme.border_subtle)
                .flex()
                .flex_col()
                .gap(px(8.0));

            if !turn.contexts.is_empty() {
                card = card.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(turn.contexts.iter().enumerate().map(|(pi, pill)| {
                            let pill_clone = pill.clone();
                            let on_pill = on_event.clone();
                            div()
                                .id(SharedString::from(format!("{tid_key}-fp{pi}")))
                                .h(px(24.0))
                                .max_w(px(280.0))
                                .px(px(8.0))
                                .rounded(px(6.0))
                                .bg(theme.panel_bg)
                                .border_1()
                                .border_color(theme.border)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .when(interactive, |d| {
                                    d.cursor_pointer()
                                        .hover(|s| s.border_color(theme.border_focused))
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            on_pill(
                                                BlockEvent::InspectFrozenPill {
                                                    pill: pill_clone.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.0))
                                        .text_color(theme.ink_muted)
                                        .child("CTX"),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.ink)
                                        .child(pill.title.clone()),
                                )
                        })),
                );
            }

            if !turn.text.is_empty() {
                card = card.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(13.5))
                        .line_height(relative(1.55))
                        .text_color(theme.ink)
                        .child(text_node(
                            format!("{tid_key}-u"),
                            turn.text.clone(),
                            interactive,
                            selection,
                            theme,
                        )),
                );
            }

            root = root.child(card);
        } else {
            // Assistant turn: crisp full-width editorial prose (no bubble chrome)
            let mut col = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(8.0));

            if let Some(ref thinking) = turn.thinking
                && !thinking.trim().is_empty()
            {
                let turn_id = turn.id.clone();
                let on_toggle = on_event.clone();
                let arrow = if turn.thinking_expanded { "▾" } else { "▸" };
                let char_count = thinking.chars().count();
                let mut drawer = div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("{tid_key}-th-btn")))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(11.0))
                            .font_family(FONT_MONO)
                            .text_color(theme.ink_muted)
                            .when(interactive, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.text_color(theme.ink))
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        on_toggle(
                                            BlockEvent::ToggleAgentThinking {
                                                panel_id,
                                                turn_id: turn_id.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                            })
                            .child(format!("{arrow} Thinking ({char_count} chars)")),
                    );
                if turn.thinking_expanded {
                    drawer = drawer.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .pl(px(10.0))
                            .py(px(6.0))
                            .border_l_2()
                            .border_color(theme.border)
                            .text_size(px(12.0))
                            .line_height(relative(1.5))
                            .text_color(theme.ink_secondary)
                            .child(text_node(
                                format!("{tid_key}-th-txt"),
                                thinking.clone(),
                                interactive,
                                selection,
                                theme,
                            )),
                    );
                }
                col = col.child(drawer);
            }

            if !turn.server_searches.is_empty() {
                col = col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .font_family(FONT_MONO)
                        .text_size(px(10.5))
                        .text_color(theme.ink_muted)
                        .child(format!(
                            "Tool search: {}",
                            turn.server_searches.join(" · ")
                        )),
                );
            }

            for (ci, call) in turn.calls.iter().enumerate() {
                col = col.child(render_tool_call_card(
                    panel_id,
                    conv.chat_id.as_deref(),
                    &format!("{tid_key}-c{ci}"),
                    call,
                    interactive,
                    theme,
                    selection,
                    on_event.clone(),
                ));
            }

            if let Some(ref rich) = turn.rich_body
                && !rich.is_empty()
            {
                col = col.child(render_rich_doc(
                    panel_id,
                    format!("{tid_key}-md"),
                    rich,
                    (panel_width_px - 40.0).max(200.0),
                    interactive,
                    allow_hover,
                    theme,
                    selection,
                    None,
                    copied_code_block,
                    on_event.clone(),
                ));
            } else if !turn.text.trim().is_empty() {
                col = col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(14.0))
                        .line_height(relative(1.62))
                        .text_color(theme.ink)
                        .child(text_node(
                            format!("{tid_key}-a"),
                            turn.text.clone(),
                            interactive,
                            selection,
                            theme,
                        )),
                );
            }

            if turn.usage_label.is_some() || turn.stop_reason_label.is_some() {
                let mut meta_parts = Vec::new();
                if let Some(ref u) = turn.usage_label {
                    meta_parts.push(u.clone());
                }
                if let Some(ref sr) = turn.stop_reason_label {
                    meta_parts.push(sr.clone());
                }
                col = col.child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(10.0))
                        .text_color(theme.ink_muted)
                        .child(meta_parts.join(" · ")),
                );
            }

            root = root.child(col);
        }
    }

    if let Some(ref tail) = conv.stream_tail {
        let mut live = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.0));
        if !tail.thinking.trim().is_empty() {
            live = live.child(
                div()
                    .w_full()
                    .min_w_0()
                    .pl(px(10.0))
                    .py(px(4.0))
                    .border_l_2()
                    .border_color(theme.border)
                    .text_size(px(12.0))
                    .line_height(relative(1.45))
                    .text_color(theme.ink_muted)
                    .child(tail.thinking.clone()),
            );
        }
        if !tail.server_searches.is_empty() {
            live = live.child(
                div()
                    .font_family(FONT_MONO)
                    .text_size(px(10.5))
                    .text_color(theme.ink_muted)
                    .child(format!("Searching tools: {}", tail.server_searches.join(" · "))),
            );
        }
        if let Some(ref rich) = conv.stream_rich_body
            && !rich.is_empty()
        {
            live = live.child(render_rich_doc(
                panel_id,
                format!("{bid}-stream-md"),
                rich,
                (panel_width_px - 40.0).max(200.0),
                interactive,
                allow_hover,
                theme,
                selection,
                None,
                copied_code_block,
                on_event.clone(),
            ));
        } else if !tail.text.is_empty() {
            live = live.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(14.0))
                    .line_height(relative(1.62))
                    .text_color(theme.ink)
                    .child(text_node(
                        format!("{bid}-stream-txt"),
                        tail.text.clone(),
                        interactive,
                        selection,
                        theme,
                    )),
            );
        }
        live = live.child(
            div()
                .font_family(FONT_MONO)
                .text_size(px(11.0))
                .text_color(theme.ink_muted)
                .child("Claude is responding…"),
        );
        root = root.child(live);
    }

    if let Some(ref err) = conv.error_banner {
        let on_retry = on_event;
        root = root.child(
            div()
                .w_full()
                .min_w_0()
                .p(px(11.0))
                .rounded(px(8.0))
                .bg(theme.alert_soft)
                .border_1()
                .border_color(theme.alert)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .line_height(relative(1.45))
                        .text_color(theme.alert)
                        .child(text_node(
                            format!("{bid}-err"),
                            err.clone(),
                            interactive,
                            selection,
                            theme,
                        )),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{bid}-retry")))
                        .flex_none()
                        .h(px(24.0))
                        .px(px(9.0))
                        .rounded(px(6.0))
                        .bg(theme.panel_bg)
                        .border_1()
                        .border_color(theme.alert)
                        .flex()
                        .items_center()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.alert)
                        .when(interactive, |d| {
                            d.cursor_pointer().hover(|s| s.opacity(0.8)).on_click(
                                move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_retry(
                                        BlockEvent::TriggerPanelAction {
                                            panel_id,
                                            action_id: "agent.retry".into(),
                                        },
                                        window,
                                        cx,
                                    );
                                },
                            )
                        })
                        .child("Retry"),
                ),
        );
    }

    root.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_tool_call_card<F>(
    panel_id: PanelId,
    chat_id: Option<&str>,
    cid: &str,
    call: &ToolCallCardView,
    interactive: bool,
    theme: &Theme,
    selection: &SharedSelection,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    if call.status == AgentCallStatus::AwaitingApproval {
        let on_allow = on_event.clone();
        let on_refuse = on_event;
        let resolved_chat_id = chat_id.unwrap_or("").to_string();
        let run_id_allow = call.run_id.clone();
        let call_id_allow = call.call_id.clone();
        let chat_id_allow = resolved_chat_id.clone();
        let run_id_refuse = call.run_id.clone();
        let call_id_refuse = call.call_id.clone();
        let chat_id_refuse = resolved_chat_id;
        let allow_enabled = call.allow_enabled;

        let args_block: AnyElement = if !call.input_fields.is_empty() {
            div()
                .w_full()
                .min_w_0()
                .p(px(9.0))
                .rounded(px(6.0))
                .bg(theme.inset_bg)
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(call.input_fields.iter().enumerate().map(|(fi, (k, v))| {
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_none()
                                .w(px(90.0))
                                .font_family(FONT_MONO)
                                .text_size(px(10.5))
                                .text_color(theme.ink_muted)
                                .child(k.clone()),
                        )
                        .child({
                            let is_long_code = v.len() > 240 || v.contains('\n');
                            let val_node = text_node(
                                format!("{cid}-ap-f{fi}"),
                                v.clone(),
                                interactive,
                                selection,
                                theme,
                            );
                            if is_long_code && interactive {
                                div()
                                    .id(SharedString::from(format!("{cid}-ap-f{fi}-scroll")))
                                    .flex_1()
                                    .min_w_0()
                                    .max_h(px(280.0))
                                    .overflow_y_scroll()
                                    .font_family(FONT_MONO)
                                    .text_size(px(11.5))
                                    .line_height(relative(1.4))
                                    .text_color(theme.ink)
                                    .child(val_node)
                                    .into_any_element()
                            } else {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .when(is_long_code, |d| d.max_h(px(280.0)).overflow_hidden())
                                    .font_family(FONT_MONO)
                                    .text_size(px(11.5))
                                    .line_height(relative(1.4))
                                    .text_color(theme.ink)
                                    .child(val_node)
                                    .into_any_element()
                            }
                        })
                }))
                .into_any_element()
        } else {
            div()
                .w_full()
                .min_w_0()
                .p(px(9.0))
                .rounded(px(6.0))
                .bg(theme.inset_bg)
                .font_family(FONT_MONO)
                .text_size(px(11.5))
                .line_height(relative(1.45))
                .text_color(theme.ink)
                .child(text_node(
                    format!("{cid}-ap-in"),
                    call.input_json.clone(),
                    interactive,
                    selection,
                    theme,
                ))
                .into_any_element()
        };

        return div()
            .w_full()
            .min_w_0()
            .p(px(12.0))
            .rounded(px(9.0))
            .bg(theme.panel_bg)
            .border_1()
            .border_color(theme.border_focused)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink)
                            .child(format!("APPROVAL REQUIRED · {}", call.action_name)),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.ink_muted)
                            .child("paused"),
                    ),
            )
            .child(args_block)
            .when_some(call.remote_decision_note.clone(), |d, note| {
                d.child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(11.0))
                        .text_color(theme.ink_secondary)
                        .child(note),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("{cid}-allow")))
                            .h(px(28.0))
                            .px(px(12.0))
                            .rounded(px(6.0))
                            .bg(if allow_enabled {
                                theme.ink
                            } else {
                                theme.inset_bg
                            })
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if allow_enabled {
                                theme.ink_inverse
                            } else {
                                theme.ink_muted
                            })
                            .when(interactive && allow_enabled, |d| {
                                d.cursor_pointer().hover(|s| s.opacity(0.84)).on_click(
                                    move |_, window, cx| {
                                        cx.stop_propagation();
                                        on_allow(
                                            BlockEvent::ResolveAgentApproval {
                                                chat_id: chat_id_allow.clone(),
                                                run_id: run_id_allow.clone(),
                                                call_id: call_id_allow.clone(),
                                                allow: true,
                                            },
                                            window,
                                            cx,
                                        );
                                    },
                                )
                            })
                            .child(if allow_enabled {
                                "Allow"
                            } else {
                                "Allow (origin device only)"
                            }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{cid}-refuse")))
                            .h(px(28.0))
                            .px(px(12.0))
                            .rounded(px(6.0))
                            .bg(theme.alert_soft)
                            .border_1()
                            .border_color(theme.alert)
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.alert)
                            .when(interactive, |d| {
                                d.cursor_pointer().hover(|s| s.opacity(0.84)).on_click(
                                    move |_, window, cx| {
                                        cx.stop_propagation();
                                        on_refuse(
                                            BlockEvent::ResolveAgentApproval {
                                                chat_id: chat_id_refuse.clone(),
                                                run_id: run_id_refuse.clone(),
                                                call_id: call_id_refuse.clone(),
                                                allow: false,
                                            },
                                            window,
                                            cx,
                                        );
                                    },
                                )
                            })
                            .child("Refuse"),
                    ),
            )
            .into_any_element();
    }

    let (glyph, status_color) = match call.status {
        AgentCallStatus::Done => ("✓", theme.ink_muted),
        AgentCallStatus::Failed | AgentCallStatus::Refused => ("✕", theme.alert),
        AgentCallStatus::Running | AgentCallStatus::Pending => ("…", theme.ink_secondary),
        AgentCallStatus::AwaitingApproval => ("!", theme.ink),
        AgentCallStatus::Cancelled => ("–", theme.ink_muted),
    };
    let label = if call.summary_label.trim().is_empty() {
        call.action_name.clone()
    } else {
        format!("{} · {}", call.action_name, call.summary_label)
    };
    let arrow = if call.expanded { "▾" } else { "▸" };
    let call_id = call.call_id.clone();
    let on_toggle = on_event;

    let mut card = div()
        .w_full()
        .min_w_0()
        .rounded(px(7.0))
        .bg(theme.inset_bg)
        .border_1()
        .border_color(if matches!(call.status, AgentCallStatus::Failed | AgentCallStatus::Refused) {
            theme.alert
        } else {
            theme.border_subtle
        })
        .flex()
        .flex_col()
        .child(
            div()
                .id(SharedString::from(format!("{cid}-hdr")))
                .w_full()
                .min_w_0()
                .px(px(10.0))
                .py(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .when(interactive, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(theme.hover_bg))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_toggle(
                                BlockEvent::ToggleAgentCall {
                                    panel_id,
                                    call_id: call_id.clone(),
                                },
                                window,
                                cx,
                            );
                        })
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_none()
                                .font_family(FONT_MONO)
                                .text_size(px(11.0))
                                .text_color(status_color)
                                .child(glyph),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(FONT_MONO)
                                .text_size(px(11.0))
                                .text_color(theme.ink_secondary)
                                .child(label),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .text_color(theme.ink_muted)
                        .child(arrow),
                ),
        );

    if call.expanded {
        let mut details = div()
            .w_full()
            .min_w_0()
            .px(px(10.0))
            .pb(px(9.0))
            .pt(px(4.0))
            .border_t_1()
            .border_color(theme.border_subtle)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .font_family(FONT_MONO)
                    .text_size(px(11.0))
                    .line_height(relative(1.45))
                    .text_color(theme.ink_secondary)
                    .child(text_node(
                        format!("{cid}-in"),
                        format!("input: {}", call.input_json),
                        interactive,
                        selection,
                        theme,
                    )),
            );
        if let Some(ref out) = call.output_preview
            && !out.is_empty()
        {
            details = details.child(
                div()
                    .w_full()
                    .min_w_0()
                    .font_family(FONT_MONO)
                    .text_size(px(11.0))
                    .line_height(relative(1.45))
                    .text_color(theme.ink)
                    .child(text_node(
                        format!("{cid}-out"),
                        format!("output: {out}"),
                        interactive,
                        selection,
                        theme,
                    )),
            );
        }
        card = card.child(details);
    }

    card.into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_composer_brick<F>(
    panel_id: PanelId,
    bid: &str,
    comp: &ComposerView,
    is_focused: bool,
    is_editing_active: bool,
    interactive: bool,
    theme: &Theme,
    editor_cursor: &SharedCursor,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let show_editing = interactive && is_focused && is_editing_active && !comp.picker_open;
    let mut box_col = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(8.0));

    // 1. Inline `+ Context` (`⌘P`) open-panel picker popover above the composer
    if comp.picker_open {
        let on_close = on_event.clone();
        let mut picker = div()
            .w_full()
            .min_w_0()
            .rounded(px(9.0))
            .bg(theme.overlay_bg)
            .border_1()
            .border_color(theme.border_focused)
            .shadow(theme.panel_shadow(true))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(10.0))
                    .py(px(7.0))
                    .border_b_1()
                    .border_color(theme.border_subtle)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(FONT_MONO)
                            .text_size(px(11.0))
                            .text_color(if comp.picker_query.is_empty() {
                                theme.ink_muted
                            } else {
                                theme.ink
                            })
                            .child(if comp.picker_query.is_empty() {
                                "Add panel context — type to filter open panels…".to_string()
                            } else {
                                format!("Filter: {}", comp.picker_query)
                            }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{bid}-pk-esc")))
                            .font_family(FONT_KEYCAP)
                            .text_size(px(10.0))
                            .text_color(theme.ink_muted)
                            .when(interactive, |d| {
                                d.cursor_pointer().on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_close(
                                        BlockEvent::ToggleComposerPicker { panel_id },
                                        window,
                                        cx,
                                    );
                                })
                            })
                            .child("Esc"),
                    ),
            );

        if comp.picker_options.is_empty() {
            picker = picker.child(
                div()
                    .px(px(10.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(theme.ink_muted)
                    .child("No matching open panels."),
            );
        } else {
            let max_show = 7usize;
            picker = picker.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .children(comp.picker_options.iter().take(max_show).enumerate().map(
                        |(idx, opt)| {
                            let is_sel = idx == comp.picker_selected;
                            let on_pick = on_event.clone();
                            div()
                                .id(SharedString::from(format!("{bid}-pk-{idx}")))
                                .w_full()
                                .min_w_0()
                                .px(px(10.0))
                                .py(px(7.0))
                                .bg(if is_sel {
                                    theme.cursor_bg
                                } else {
                                    theme.overlay_bg
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .when(interactive, |d| {
                                    d.cursor_pointer()
                                        .hover(|s| s.bg(theme.hover_bg))
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            on_pick(
                                                BlockEvent::SelectComposerPicker {
                                                    panel_id,
                                                    index: idx,
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .flex_none()
                                                .font_family(FONT_MONO)
                                                .text_size(px(10.0))
                                                .text_color(theme.ink_muted)
                                                .child(opt.kind_label.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(12.5))
                                                .font_weight(if is_sel {
                                                    FontWeight::MEDIUM
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(theme.ink)
                                                .child(opt.title.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.5))
                                        .text_color(theme.ink_muted)
                                        .child(if opt.already_attached {
                                            format!("✓ {}", opt.location_label)
                                        } else {
                                            opt.location_label.clone()
                                        }),
                                )
                        },
                    )),
            );
        }
        box_col = box_col.child(picker);
    }

    // 2. Live Composer Context Pills row (clickable to inspect + `×` to remove)
    if !comp.pills.is_empty() {
        box_col = box_col.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .children(comp.pills.iter().enumerate().map(|(pi, pill)| {
                    let key_for_inspect = pill.key.clone();
                    let on_inspect = on_event.clone();
                    let on_remove = on_event.clone();
                    div()
                        .h(px(26.0))
                        .max_w(px(280.0))
                        .rounded(px(6.0))
                        .bg(theme.inset_bg)
                        .border_1()
                        .border_color(theme.border)
                        .flex()
                        .flex_row()
                        .items_center()
                        .overflow_hidden()
                        .child(
                            div()
                                .id(SharedString::from(format!("{bid}-lp-{pi}")))
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .pl(px(8.0))
                                .pr(px(5.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .when(interactive, |d| {
                                    d.cursor_pointer()
                                        .hover(|s| s.bg(theme.hover_bg))
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            on_inspect(
                                                BlockEvent::InspectLivePill {
                                                    key: key_for_inspect.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.0))
                                        .text_color(theme.ink_muted)
                                        .child(pill.kind_label.clone()),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.ink)
                                        .child(pill.title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("{bid}-lp-rm-{pi}")))
                                .flex_none()
                                .w(px(22.0))
                                .h_full()
                                .border_l_1()
                                .border_color(theme.border_subtle)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.5))
                                .text_color(theme.ink_muted)
                                .when(interactive, |d| {
                                    d.cursor_pointer()
                                        .hover(|s| s.text_color(theme.alert).bg(theme.alert_soft))
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            on_remove(
                                                BlockEvent::RemoveComposerPill {
                                                    panel_id,
                                                    index: pi,
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                })
                                .child("×"),
                        )
                })),
        );
    }

    // 3. Multiline Composer Input Box
    let on_focus_down = on_event.clone();
    let on_caret_focus = on_event.clone();
    let input_box = div()
        .id(SharedString::from(format!("{bid}-comp-in")))
        .w_full()
        .min_w_0()
        .min_h(px(58.0))
        .max_h(px(160.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(9.0))
        .bg(theme.panel_bg)
        .border_1()
        .border_color(if show_editing {
            theme.border_focused
        } else {
            theme.border
        })
        .text_size(px(13.5))
        .line_height(relative(1.5))
        .text_color(theme.ink)
        .when(interactive, |d| {
            d.cursor_text().on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_focus_down(BlockEvent::FocusEditor { panel_id }, window, cx);
            })
        })
        .child(if interactive {
            EditableText::new(
                format!("{bid}-comp-txt"),
                comp.text.clone(),
                Some(SharedString::from(comp.placeholder.clone())),
                editor_cursor.clone(),
                show_editing,
                theme.text_selection_bg,
                theme.ink,
                theme.ink_muted,
            )
            .on_focus(move |window, cx| {
                on_caret_focus(BlockEvent::FocusEditorAtCaret { panel_id }, window, cx);
            })
            .into_any_element()
        } else {
            div()
                .text_color(if comp.text.is_empty() {
                    theme.ink_muted
                } else {
                    theme.ink
                })
                .child(if comp.text.is_empty() {
                    comp.placeholder.clone()
                } else {
                    comp.text.clone()
                })
                .into_any_element()
        });

    // 4. Bottom Utility Row: `+ Context ⌘P` · Model Selector · `Send ⏎` / `Stop ⌘.`
    let on_picker = on_event.clone();
    let on_submit = on_event.clone();
    let can_send = !comp.text.trim().is_empty() && !comp.busy;

    let utility_row = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id(SharedString::from(format!("{bid}-add-ctx")))
                        .h(px(24.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .bg(if comp.picker_open {
                            theme.ink
                        } else {
                            theme.inset_bg
                        })
                        .border_1()
                        .border_color(if comp.picker_open {
                            theme.ink
                        } else {
                            theme.border
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if comp.picker_open {
                            theme.ink_inverse
                        } else {
                            theme.ink_secondary
                        })
                        .when(interactive, |d| {
                            d.cursor_pointer().hover(|s| s.opacity(0.82)).on_click(
                                move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_picker(
                                        BlockEvent::ToggleComposerPicker { panel_id },
                                        window,
                                        cx,
                                    );
                                },
                            )
                        })
                        .child("+ Context")
                        .child(
                            div()
                                .font_family(FONT_KEYCAP)
                                .text_size(px(10.0))
                                .text_color(if comp.picker_open {
                                    theme.ink_inverse
                                } else {
                                    theme.ink_muted
                                })
                                .child("⌘P"),
                        ),
                )
                .children(comp.model_options.iter().enumerate().map(|(mi, opt)| {
                    let is_active = opt.value == comp.model_id;
                    let model_id = opt.value.clone();
                    let on_model = on_event.clone();
                    div()
                        .id(SharedString::from(format!("{bid}-mdl-{mi}")))
                        .h(px(24.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .bg(if is_active {
                            theme.ink
                        } else {
                            theme.panel_bg
                        })
                        .border_1()
                        .border_color(if is_active {
                            theme.ink
                        } else {
                            theme.border_subtle
                        })
                        .flex()
                        .items_center()
                        .text_size(px(11.0))
                        .font_weight(if is_active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_active {
                            theme.ink_inverse
                        } else {
                            theme.ink_muted
                        })
                        .when(interactive && !comp.model_locked, |d| {
                            d.cursor_pointer().hover(|s| s.opacity(0.82)).on_click(
                                move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_model(
                                        BlockEvent::SelectAgentModel {
                                            panel_id,
                                            model_id: model_id.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                },
                            )
                        })
                        .child(opt.label.clone())
                })),
        )
        .child(if comp.busy {
            div()
                .id(SharedString::from(format!("{bid}-stop")))
                .flex_none()
                .h(px(26.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .bg(theme.alert_soft)
                .border_1()
                .border_color(theme.alert)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.alert)
                .when(interactive, |d| {
                    d.cursor_pointer().hover(|s| s.opacity(0.84)).on_click(
                        move |_, window, cx| {
                            cx.stop_propagation();
                            on_submit(
                                BlockEvent::TriggerPanelAction {
                                    panel_id,
                                    action_id: "agent.stop".into(),
                                },
                                window,
                                cx,
                            );
                        },
                    )
                })
                .child("Stop")
                .child(
                    div()
                        .font_family(FONT_KEYCAP)
                        .text_size(px(10.0))
                        .child("⌘."),
                )
        } else {
            div()
                .id(SharedString::from(format!("{bid}-send")))
                .flex_none()
                .h(px(26.0))
                .px(px(11.0))
                .rounded(px(6.0))
                .bg(if can_send { theme.ink } else { theme.inset_bg })
                .border_1()
                .border_color(if can_send { theme.ink } else { theme.border })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if can_send {
                    theme.ink_inverse
                } else {
                    theme.ink_muted
                })
                .when(interactive && can_send, |d| {
                    d.cursor_pointer().hover(|s| s.opacity(0.84)).on_click(
                        move |_, window, cx| {
                            cx.stop_propagation();
                            on_submit(BlockEvent::SendAgentComposer { panel_id }, window, cx);
                        },
                    )
                })
                .child("Send")
                .child(
                    div()
                        .font_family(FONT_KEYCAP)
                        .text_size(px(10.0))
                        .child("⏎"),
                )
        });

    box_col = box_col.child(input_box).child(utility_row);

    div()
        .w_full()
        .min_w_0()
        .pt(px(10.0))
        .border_t_1()
        .border_color(theme.border_subtle)
        .child(box_col)
        .into_any_element()
}

/// Renders native Rust-owned AI approval cards injected above a custom panel's JS tree.
/// Strictly outside custom-panel JS control: neither styling, labels, nor Allow/Refuse
/// handlers can be overridden or spoofed by panel scripts.
#[allow(clippy::too_many_arguments)]
pub fn render_panel_approvals_brick<F>(
    panel_id: PanelId,
    bid: &str,
    cards: &[PanelApprovalCard],
    interactive: bool,
    theme: &Theme,
    selection: &SharedSelection,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    if cards.is_empty() {
        return div().into_any_element();
    }

    let mut stack = div()
        .flex_none()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(10.0));

    for (idx, card) in cards.iter().enumerate() {
        let cid = format!("{bid}-pa{idx}");
        let action_title = sanitize_single_line(&card.action_name);
        let origin_label = sanitize_single_line(&card.origin_label);
        let summary_label = sanitize_single_line(&card.summary_label);
        let prompt_preview = sanitize_single_line(&card.prompt_preview);

        if !interactive {
            stack = stack.child(
                div()
                    .w_full()
                    .min_w_0()
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .bg(theme.panel_bg)
                    .border_1()
                    .border_color(theme.border_focused)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink)
                            .child(format!("AI APPROVAL · {action_title}")),
                    )
                    .when(!origin_label.is_empty(), |d| {
                        d.child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(10.0))
                                .text_color(theme.ink_muted)
                                .child(origin_label),
                        )
                    }),
            );
            continue;
        }

        let on_inspect = on_event.clone();
        let on_allow = on_event.clone();
        let on_refuse = on_event.clone();

        let inspect_chat_id = card.chat_id.clone();
        let inspect_label = if origin_label.is_empty() {
            "Panel AI Run".to_string()
        } else {
            format!("AI · {origin_label}")
        };
        let chat_id_allow = card.chat_id.clone();
        let run_id_allow = card.run_id.clone();
        let call_id_allow = card.call_id.clone();
        let chat_id_refuse = card.chat_id.clone();
        let run_id_refuse = card.run_id.clone();
        let call_id_refuse = card.call_id.clone();
        let allow_enabled = card.allow_enabled;

        let args_block: Option<AnyElement> = if !card.input_fields.is_empty() {
            Some(
                div()
                    .w_full()
                    .min_w_0()
                    .p(px(9.0))
                    .rounded(px(6.0))
                    .bg(theme.inset_bg)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .children(card.input_fields.iter().enumerate().map(|(fi, (k, v))| {
                        let key_label = sanitize_single_line(k);
                        let is_long_code = v.len() > 240 || v.contains('\n');
                        let val_node = text_node(
                            format!("{cid}-f{fi}"),
                            v.clone(),
                            interactive,
                            selection,
                            theme,
                        );
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_start()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(96.0))
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.5))
                                    .text_color(theme.ink_muted)
                                    .child(key_label),
                            )
                            .child(if is_long_code {
                                div()
                                    .id(SharedString::from(format!("{cid}-f{fi}-scroll")))
                                    .flex_1()
                                    .min_w_0()
                                    .max_h(px(280.0))
                                    .overflow_y_scroll()
                                    .font_family(FONT_MONO)
                                    .text_size(px(11.5))
                                    .line_height(relative(1.4))
                                    .text_color(theme.ink)
                                    .child(val_node)
                                    .into_any_element()
                            } else {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(FONT_MONO)
                                    .text_size(px(11.5))
                                    .line_height(relative(1.4))
                                    .text_color(theme.ink)
                                    .child(val_node)
                                    .into_any_element()
                            })
                    }))
                    .into_any_element(),
            )
        } else if !card.input_json.is_empty() {
            Some(
                div()
                    .w_full()
                    .min_w_0()
                    .p(px(9.0))
                    .rounded(px(6.0))
                    .bg(theme.inset_bg)
                    .font_family(FONT_MONO)
                    .text_size(px(11.5))
                    .line_height(relative(1.45))
                    .text_color(theme.ink)
                    .child(text_node(
                        format!("{cid}-in"),
                        card.input_json.clone(),
                        interactive,
                        selection,
                        theme,
                    ))
                    .into_any_element(),
            )
        } else {
            None
        };

        let mut card_div = div()
            .w_full()
            .min_w_0()
            .p(px(12.0))
            .rounded(px(9.0))
            .bg(theme.panel_bg)
            .border_1()
            .border_color(theme.border_focused)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(FONT_MONO)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink)
                            .child(format!("AI APPROVAL · {action_title}")),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{cid}-inspect")))
                            .flex_none()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(theme.border)
                            .font_family(FONT_MONO)
                            .text_size(px(10.5))
                            .text_color(theme.ink_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.inset_bg).text_color(theme.ink))
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                on_inspect(
                                    BlockEvent::OpenLink {
                                        panel_id,
                                        target: NavTarget::new(
                                            "agent.session",
                                            format!("chat:{inspect_chat_id}"),
                                            inspect_label.clone(),
                                        ),
                                    },
                                    window,
                                    cx,
                                );
                            })
                            .child("Inspect Run"),
                    ),
            );

        if !origin_label.is_empty() || (!summary_label.is_empty() && summary_label != action_title)
        {
            let mut meta_text = origin_label;
            if !summary_label.is_empty() && summary_label != action_title {
                if !meta_text.is_empty() {
                    meta_text.push_str(" · ");
                }
                meta_text.push_str(&summary_label);
            }
            card_div = card_div.child(
                div()
                    .w_full()
                    .min_w_0()
                    .font_family(FONT_MONO)
                    .text_size(px(10.5))
                    .text_color(theme.ink_muted)
                    .child(meta_text),
            );
        }

        if !prompt_preview.is_empty() {
            card_div = card_div.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(12.0))
                    .line_height(relative(1.4))
                    .text_color(theme.ink_secondary)
                    .child(text_node(
                        format!("{cid}-prompt"),
                        prompt_preview,
                        interactive,
                        selection,
                        theme,
                    )),
            );
        }

        if let Some(args) = args_block {
            card_div = card_div.child(args);
        }

        card_div = card_div.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id(SharedString::from(format!("{cid}-allow")))
                        .h(px(28.0))
                        .px(px(12.0))
                        .rounded(px(6.0))
                        .bg(if allow_enabled {
                            theme.ink
                        } else {
                            theme.inset_bg
                        })
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if allow_enabled {
                            theme.ink_inverse
                        } else {
                            theme.ink_muted
                        })
                        .when(allow_enabled, |d| {
                            d.cursor_pointer().hover(|s| s.opacity(0.84)).on_click(
                                move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_allow(
                                        BlockEvent::ResolveAgentApproval {
                                            chat_id: chat_id_allow.clone(),
                                            run_id: run_id_allow.clone(),
                                            call_id: call_id_allow.clone(),
                                            allow: true,
                                        },
                                        window,
                                        cx,
                                    );
                                },
                            )
                        })
                        .child(if allow_enabled {
                            "Allow"
                        } else {
                            "Allow (origin device only)"
                        }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{cid}-refuse")))
                        .h(px(28.0))
                        .px(px(12.0))
                        .rounded(px(6.0))
                        .bg(theme.alert_soft)
                        .border_1()
                        .border_color(theme.alert)
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.alert)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.84))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_refuse(
                                BlockEvent::ResolveAgentApproval {
                                    chat_id: chat_id_refuse.clone(),
                                    run_id: run_id_refuse.clone(),
                                    call_id: call_id_refuse.clone(),
                                    allow: false,
                                },
                                window,
                                cx,
                            );
                        })
                        .child("Refuse"),
                ),
        );

        stack = stack.child(card_div);
    }

    stack.into_any_element()
}
