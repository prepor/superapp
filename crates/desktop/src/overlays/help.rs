//! `?` / `⌘/` Power-user Help & System Panels sheet with focused-by-open live search.

use gpui::{AnyElement, FontWeight, ScrollHandle, SharedString, Window, div, prelude::*, px, relative};
use superapp_core::{PanelKey, ShellState};

use crate::text_input::{EditableText, SharedCursor};
use crate::theme::{FONT_KEYCAP, FONT_MONO, Theme};

use super::{OverlayAction, mono_pill};

fn matches_help_query(tokens: &[String], haystacks: &[&str]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    tokens.iter().all(|tok| {
        haystacks
            .iter()
            .any(|h| h.to_ascii_lowercase().contains(tok.as_str()))
    })
}

/// Power-user Help modal: focused-by-open search, global + Mail keybindings, and direct launchers
/// to System Panels (Effects log, SQL Explorer, Agents, Context Inspector, Nav History).
pub fn render_help_overlay<F>(
    state: &ShellState,
    theme: &Theme,
    query: &str,
    help_cursor: &SharedCursor,
    scroll_handle: &ScrollHandle,
    on_action: F,
) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let close_scrim = on_action.clone();
    let close_btn = on_action.clone();

    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let sections_data: &[(&'static str, &[(&'static str, &'static str)])] = &[
        (
            "WORKSPACE & NAVIGATION",
            &[
                ("⌘O / ⌘0", "Overview grid zoom & DnD"),
                ("⌃Tab / ⌃⇧Tab", "Switch recent Locus (hold ⌃)"),
                ("⌘K", "Launcher (new locus by default, ⌘⏎ sidebar)"),
                ("⌘1 .. ⌘9", "Switch active Locus"),
                ("⌘← / ⌘→", "Move focus Parent ↔ Child (works in text inputs)"),
                ("⌘[ / ⌘]", "Navigational History Back / Forward"),
                ("⌘Y", "Open Navigational History"),
                ("⌘W", "Close focused panel"),
                ("⌘- / ⌘+", "Narrow / widen panel (4..12u)"),
                ("⇧⌘F", "Toggle panel fullscreen (Esc or opening child exits)"),
            ],
        ),
        (
            "MAIL",
            &[
                ("e", "Archive / move back to Inbox"),
                ("⌫", "Move to Trash (Delete Forever in Trash/Spam)"),
                ("!", "Mark as Spam"),
                ("m", "Toggle Read / Unread"),
                ("r / a / f", "Reply / Reply All / Forward"),
                ("d", "Edit existing unsent Draft on thread"),
                ("⇧⌘⌫ / ⌘⌫", "Discard draft (works while typing with ⇧⌘⌫; ⌫ in Drafts folder)"),
                ("c", "Compose new email"),
                ("o", "Open raw HTML in browser"),
                ("x", "Unsubscribe (when available)"),
                ("g", "Switch folder (Inbox / Archive / Sent / Drafts / Spam / Trash)"),
                ("⇧R / ⇧A", "Sync mail / Manage Mail Accounts (in Inbox)"),
            ],
        ),
        (
            "AGENTS",
            &[
                ("⇧⌘A", "Ask Claude about focused panel (attaches context pill)"),
                ("⌘I → ⌘V", "Copy any panel's context and paste as pill into chat"),
                ("⌘P", "Attach open panel context from inline picker across all Loci"),
                ("⏎ / ⇧⏎", "Send chat message / insert newline in composer"),
                ("⌘.", "Stop active streaming agent run"),
            ],
        ),
        (
            "RIGHT 1/3 SIDEBAR",
            &[
                ("⌘\\ / ⌘B", "Toggle right 1/3 sidebar"),
                ("⇧⌘\\", "Cross focus Main ↔ Sidebar"),
                ("⌘↑ / ⌘↓", "Cycle sidebar hierarchies (works in text inputs)"),
                ("⌥⌘1..9", "Jump to sidebar hierarchy"),
                ("⇧⌘S", "Move panel (+ children) to sidebar"),
                ("⇧⌘M", "Move panel (+ children) to main"),
                ("⇧⌘E", "Extract panel (+ children) to new locus"),
            ],
        ),
        (
            "LISTS · EDITING · SYSTEM",
            &[
                ("/", "Filter list (@tag @not:tag search)"),
                ("↑ ↓ / j k", "Move cursor & update Preview"),
                ("Space", "Toggle mark on row (mark / unmark)"),
                ("⇧↑ / ⇧↓", "Range select / shrink back"),
                ("Esc / ⌘D", "Deselect all marks"),
                ("⌘A / ⇧⌘A", "Toggle mark all / clear marks"),
                ("⏎", "Open focused / edit text"),
                ("⌘A/C/X/V · ⌃A/E/K", "Native macOS text editing shortcuts"),
                ("⌘Z / ⇧⌘Z", "Panel-local undo / redo"),
                ("⌘I / ⇧⌘I", "Copy / inspect Panel Context"),
                ("⇧⌘L", "Open Effects system panel"),
                ("? / ⌘/", "Toggle this Help modal"),
            ],
        ),
    ];

    let mut filtered_sections: Vec<(&'static str, Vec<(&'static str, &'static str)>)> = Vec::new();
    let mut shortcut_matches = 0usize;
    for &(title, rows) in sections_data {
        let matched: Vec<(&'static str, &'static str)> = rows
            .iter()
            .copied()
            .filter(|&(keys, desc)| {
                let key_alias = if keys.contains('⌫') {
                    "backspace delete trash"
                } else {
                    ""
                };
                matches_help_query(&tokens, &[title, keys, desc, key_alias])
            })
            .collect();
        shortcut_matches += matched.len();
        if !matched.is_empty() {
            filtered_sections.push((title, matched));
        }
    }

    let total_effects = state.effects.records().len();
    let failed_effects = state.effects.failed_count();
    let sql_count = state.store.sql_tables.len();
    let agent_count = if state.store.agents_live_mode {
        state.store.agents.chats.len()
    } else {
        state.store.agent_sessions.len()
    };
    let history_count = state.history.entries().len();
    let focused_title = state
        .focused_panel_id()
        .map(|pid| state.panel_title(pid))
        .unwrap_or_else(|| "none".into());

    let effects_meta = if failed_effects > 0 {
        format!("{} recorded · {} failed", total_effects, failed_effects)
    } else {
        format!("{} recorded", total_effects)
    };

    let open_effects_sb = on_action.clone();
    let open_effects_nl = on_action.clone();
    let open_sql_sb = on_action.clone();
    let open_sql_nl = on_action.clone();
    let open_agents_sb = on_action.clone();
    let open_agents_nl = on_action.clone();
    let open_custom_sb = on_action.clone();
    let open_custom_nl = on_action.clone();
    let custom_count = state.store.custom_panels.panels.len();
    let open_ctx = on_action.clone();
    let open_hist = on_action.clone();
    let open_hist_sb = on_action.clone();
    let open_hist_nl = on_action.clone();

    let mut panel_cards: Vec<AnyElement> = Vec::new();
    if matches_help_query(
        &tokens,
        &[
            "SYSTEM PANELS",
            "Effects",
            "All emitted side effects mail notes files clipboard sync retry payload inspector",
        ],
    ) {
        panel_cards.push(system_panel_card(
            "sys-effects",
            "Effects",
            "All emitted side effects (mail, notes, files, clipboard, sync) with retry & payload inspector.",
            &effects_meta,
            failed_effects > 0,
            theme,
            vec![
                mono_pill("hp-eff-sb".into(), "Sidebar", true, theme, move |w, cx| {
                    open_effects_sb(OverlayAction::OpenEffects { in_sidebar: true }, w, cx);
                }),
                mono_pill(
                    "hp-eff-nl".into(),
                    "New Locus",
                    false,
                    theme,
                    move |w, cx| {
                        open_effects_nl(OverlayAction::OpenEffects { in_sidebar: false }, w, cx);
                    },
                ),
            ],
        ));
    }
    if matches_help_query(
        &tokens,
        &[
            "SYSTEM PANELS",
            "SQL Explorer",
            "Local relational tables schemas query rows database",
        ],
    ) {
        panel_cards.push(system_panel_card(
            "sys-sql",
            "SQL Explorer",
            "Local relational tables, schemas, and query rows.",
            &format!("{} tables", sql_count),
            false,
            theme,
            vec![
                mono_pill("hp-sql-sb".into(), "Sidebar", false, theme, move |w, cx| {
                    open_sql_sb(
                        OverlayAction::LaunchSidebar {
                            key: PanelKey::new("sql.tables", "local"),
                            focus_sidebar: true,
                        },
                        w,
                        cx,
                    );
                }),
                mono_pill(
                    "hp-sql-nl".into(),
                    "New Locus",
                    false,
                    theme,
                    move |w, cx| {
                        open_sql_nl(
                            OverlayAction::LaunchNewLocus(PanelKey::new("sql.tables", "local")),
                            w,
                            cx,
                        );
                    },
                ),
            ],
        ));
    }
    if matches_help_query(
        &tokens,
        &[
            "SYSTEM PANELS",
            "Agents",
            "Context-attached background sessions transcripts",
        ],
    ) {
        panel_cards.push(system_panel_card(
            "sys-agents",
            "Agents",
            "Context-attached background sessions and transcripts.",
            &format!("{} sessions", agent_count),
            false,
            theme,
            vec![
                mono_pill("hp-ag-sb".into(), "Sidebar", false, theme, move |w, cx| {
                    open_agents_sb(
                        OverlayAction::LaunchSidebar {
                            key: PanelKey::new("agent.sessions", "all"),
                            focus_sidebar: true,
                        },
                        w,
                        cx,
                    );
                }),
                mono_pill("hp-ag-nl".into(), "New Locus", false, theme, move |w, cx| {
                    open_agents_nl(
                        OverlayAction::LaunchNewLocus(PanelKey::new("agent.sessions", "all")),
                        w,
                        cx,
                    );
                }),
            ],
        ));
    }
    if matches_help_query(
        &tokens,
        &[
            "SYSTEM PANELS",
            "Custom Panels",
            "Agent-authored custom panels QuickJS plugins scripts hot reload",
        ],
    ) {
        panel_cards.push(system_panel_card(
            "sys-custom-panels",
            "Custom Panels",
            "Agent-authored live custom panels (QuickJS-NG, hot-reloaded across macOS & Fold 8).",
            &format!("{} installed", custom_count),
            false,
            theme,
            vec![
                mono_pill("hp-cp-sb".into(), "Sidebar", false, theme, move |w, cx| {
                    open_custom_sb(
                        OverlayAction::LaunchSidebar {
                            key: PanelKey::new("custom.panels", "all"),
                            focus_sidebar: true,
                        },
                        w,
                        cx,
                    );
                }),
                mono_pill("hp-cp-nl".into(), "New Locus", false, theme, move |w, cx| {
                    open_custom_nl(
                        OverlayAction::LaunchNewLocus(PanelKey::new("custom.panels", "all")),
                        w,
                        cx,
                    );
                }),
            ],
        ));
    }
    if matches_help_query(
        &tokens,
        &[
            "SYSTEM PANELS",
            "Panel Context",
            "Identity hierarchy links SQL queries actions focused panel inspect",
        ],
    ) {
        panel_cards.push(system_panel_card(
            "sys-ctx",
            "Panel Context",
            "Identity, hierarchy links, SQL queries, and actions of focused panel.",
            &format!("focused: {}", focused_title),
            false,
            theme,
            vec![mono_pill(
                "hp-ctx-open".into(),
                "Inspect",
                false,
                theme,
                move |w, cx| {
                    open_ctx(OverlayAction::OpenContextInspector, w, cx);
                },
            )],
        ));
    }
    if matches_help_query(
        &tokens,
        &[
            "SYSTEM PANELS",
            "Navigation History",
            "Filterable timeline opened closed focused panels",
        ],
    ) {
        panel_cards.push(system_panel_card(
            "sys-hist",
            "Navigation History",
            "Filterable timeline of opened, closed, and focused panels.",
            &format!("{} entries", history_count),
            false,
            theme,
            vec![
                mono_pill("hp-hist-sb".into(), "Sidebar", false, theme, move |w, cx| {
                    open_hist_sb(
                        OverlayAction::LaunchSidebar {
                            key: PanelKey::new("system.history", "all"),
                            focus_sidebar: true,
                        },
                        w,
                        cx,
                    );
                }),
                mono_pill(
                    "hp-hist-nl".into(),
                    "New Locus",
                    false,
                    theme,
                    move |w, cx| {
                        open_hist_nl(
                            OverlayAction::LaunchNewLocus(PanelKey::new("system.history", "all")),
                            w,
                            cx,
                        );
                    },
                ),
                mono_pill(
                    "hp-hist-open".into(),
                    "Sheet ⌘Y",
                    false,
                    theme,
                    move |w, cx| {
                        open_hist(OverlayAction::OpenHistory, w, cx);
                    },
                ),
            ],
        ));
    }

    let total_matches = shortcut_matches + panel_cards.len();

    div()
        .id("help-scrim")
        .occlude()
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .p(px(28.0))
        .flex()
        .items_center()
        .justify_center()
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| close_scrim(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("help-sheet")
                .w(px(840.0))
                .max_w_full()
                .h(px(640.0))
                .max_h_full()
                .rounded(px(14.0))
                .bg(theme.overlay_bg)
                .border_1()
                .border_color(theme.border_focused)
                .shadow(theme.overlay_shadow())
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex_none()
                        .px(px(22.0))
                        .pt(px(14.0))
                        .pb(px(12.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.ink_muted)
                                                .child("SYSTEM · REFERENCE"),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(24.0))
                                                .font_weight(FontWeight::LIGHT)
                                                .text_color(theme.ink)
                                                .child("help & system panels"),
                                        ),
                                )
                                .child(mono_pill(
                                    "help-close".into(),
                                    "Esc",
                                    false,
                                    theme,
                                    move |w, cx| {
                                        close_btn(OverlayAction::Close, w, cx);
                                    },
                                )),
                        )
                        // Focused-by-open monochrome search field
                        .child(
                            div()
                                .w_full()
                                .h(px(34.0))
                                .px(px(11.0))
                                .rounded(px(8.0))
                                .bg(theme.inset_bg)
                                .border_1()
                                .border_color(theme.border_focused)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family(FONT_MONO)
                                        .text_size(px(11.0))
                                        .text_color(theme.ink_muted)
                                        .child("/"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_size(px(13.5))
                                        .text_color(theme.ink)
                                        .child(EditableText::new(
                                            "help-query-input",
                                            query.to_string(),
                                            Some("search shortcuts & system panels...".into()),
                                            help_cursor.clone(),
                                            true,
                                            theme.text_selection_bg,
                                            theme.ink,
                                            theme.ink_muted,
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.5))
                                        .text_color(theme.ink_muted)
                                        .child(format!("{}", total_matches)),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("help-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(scroll_handle)
                        .p(px(22.0))
                        .flex()
                        .flex_col()
                        .child(if total_matches == 0 {
                            div()
                                .w_full()
                                .py(px(32.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(13.0))
                                .text_color(theme.ink_muted)
                                .child(format!("No shortcuts or panels matching \"{}\"", query.trim()))
                                .into_any_element()
                        } else {
                            div()
                                .flex_none()
                                .flex()
                                .flex_row()
                                .items_start()
                                .gap(px(24.0))
                                .when(!filtered_sections.is_empty(), |row| {
                                    row.child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(16.0))
                                            .children(filtered_sections.into_iter().map(
                                                |(title, rows)| help_section(title, &rows, theme),
                                            )),
                                    )
                                })
                                .when(!panel_cards.is_empty(), |row| {
                                    row.child(
                                        div()
                                            .w(px(320.0))
                                            .flex_none()
                                            .when(shortcut_matches > 0, |col| {
                                                col.pl(px(20.0))
                                                    .border_l_1()
                                                    .border_color(theme.border_subtle)
                                            })
                                            .flex()
                                            .flex_col()
                                            .gap(px(10.0))
                                            .child(
                                                div()
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.ink_muted)
                                                    .child("SYSTEM PANELS"),
                                            )
                                            .children(panel_cards)
                                            .when(tokens.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .mt(px(4.0))
                                                        .p(px(10.0))
                                                        .rounded(px(8.0))
                                                        .border_1()
                                                        .border_dashed()
                                                        .border_color(theme.border)
                                                        .flex()
                                                        .flex_col()
                                                        .gap(px(3.0))
                                                        .child(
                                                            div()
                                                                .text_size(px(9.5))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(theme.ink_muted)
                                                                .child("FUTURE SYSTEM PANELS"),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(11.0))
                                                                .text_color(theme.ink_muted)
                                                                .child("Diagnostics · Sync Queue · Keymap · Settings"),
                                                        ),
                                                )
                                            }),
                                    )
                                })
                                .into_any_element()
                        }),
                ),
        )
        .into_any_element()
}

fn help_section(
    title: &'static str,
    rows: &[(&'static str, &'static str)],
    theme: &Theme,
) -> AnyElement {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.ink_muted)
                .mb(px(2.0))
                .child(title),
        )
        .children(rows.iter().map(|(keys, desc)| {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .py(px(2.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.0))
                        .text_color(theme.ink_secondary)
                        .child(*desc),
                )
                .child(
                    div()
                        .flex_none()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(theme.keycap_bg)
                        .border_1()
                        .border_color(theme.keycap_border)
                        .font_family(FONT_KEYCAP)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.ink)
                        .child(*keys),
                )
        }))
        .into_any_element()
}

fn system_panel_card(
    id: &'static str,
    title: &'static str,
    desc: &'static str,
    meta: &str,
    alert_meta: bool,
    theme: &Theme,
    buttons: Vec<AnyElement>,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .p(px(11.0))
        .rounded(px(9.0))
        .bg(theme.inset_bg)
        .border_1()
        .border_color(if alert_meta {
            theme.alert.opacity(0.45)
        } else {
            theme.border_subtle
        })
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .items_baseline()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ink)
                        .child(title),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(FONT_MONO)
                        .text_size(px(10.0))
                        .text_color(if alert_meta {
                            theme.alert
                        } else {
                            theme.ink_muted
                        })
                        .child(meta.to_string()),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(11.5))
                .line_height(relative(1.4))
                .text_color(theme.ink_secondary)
                .child(desc),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .children(buttons),
        )
        .into_any_element()
}
