//! Lightweight true-monochrome sheets for Launcher, Context Inspector, and Nav History.
//! (Overview is no longer a modal — it lives in `overview.rs` as a smooth zoom-out canvas.)

use gpui::{AnyElement, FontWeight, ScrollHandle, SharedString, Window, div, prelude::*, px, relative};
use superapp_core::{LocusId, PanelId, PanelKey, ShellState, Tone};

use crate::selectable::{SelectableText, SharedSelection};
use crate::theme::{FONT_MONO, Theme};

#[derive(Clone, Debug)]
pub enum OverlayAction {
    Close,
    LaunchMain(PanelKey),
    LaunchNewLocus(PanelKey),
    LaunchSidebar {
        key: PanelKey,
        focus_sidebar: bool,
    },
    SwitchExisting(PanelId),
    MoveExistingToSidebar(PanelId),
    ExtractExistingToLocus(PanelId),
    CopyContextMarkdown,
    JumpHistory(usize),
    HistoryBack,
    HistoryForward,
    OpenEffects {
        in_sidebar: bool,
    },
    OpenHistory,
    OpenContextInspector,
    CommitLocusSwitcher(LocusId),
    CancelLocusSwitcher,
}

pub fn render_launcher<F>(state: &ShellState, theme: &Theme, on_action: F) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let results = state.launcher_results();
    let sel = state.launcher_selected.min(results.len().saturating_sub(1));
    let main_is_empty = state.current_locus().main.is_empty();
    let close_cb = on_action.clone();

    div()
        .id("launcher-scrim")
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .flex()
        .items_start()
        .justify_center()
        .pt(px(80.0))
        .on_click(move |_, window, cx| close_cb(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("launcher-sheet")
                .w(px(680.0))
                .h(px(520.0))
                .max_h_full()
                .rounded(px(14.0))
                .bg(theme.overlay_bg)
                .border_1()
                .border_color(theme.border_focused)
                .shadow(theme.overlay_shadow())
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_click(|_, _, _| {})
                .child(
                    div()
                        .flex_none()
                        .px(px(20.0))
                        .py(px(14.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(if state.launcher_query.is_empty() {
                                    theme.ink_muted
                                } else {
                                    theme.ink
                                })
                                .child(if state.launcher_query.is_empty() {
                                    "launch or relocate panel...".into()
                                } else {
                                    format!("{}▏", state.launcher_query)
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.0))
                                .font_family(FONT_MONO)
                                .text_color(theme.ink_muted)
                                .child(format!("{}", results.len())),
                        ),
                )
                .child(
                    div()
                        .id("launcher-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(results.into_iter().enumerate().map(|(idx, item)| {
                            let is_sel = idx == sel;
                            let tpl = item.template;
                            let existing = item.existing;
                            let on_primary = on_action.clone();
                            let on_secondary = on_action.clone();
                            let on_tertiary = on_action.clone();

                            div()
                                .id(SharedString::from(format!("lr-{}", idx)))
                                .px(px(12.0))
                                .py(px(9.0))
                                .rounded(px(8.0))
                                .bg(if is_sel {
                                    theme.cursor_bg
                                } else {
                                    gpui::transparent_black()
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(7.0))
                                                .child(
                                                    div()
                                                        .flex_none()
                                                        .text_size(px(9.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(theme.ink_muted)
                                                        .child(tpl.kind_label.to_uppercase()),
                                                )
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(13.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.ink)
                                                        .child(tpl.title.clone()),
                                                )
                                                .when_some(existing.clone(), |this, ex| {
                                                    this.child(
                                                        div()
                                                            .flex_none()
                                                            .px(px(5.5))
                                                            .py(px(1.0))
                                                            .rounded(px(4.0))
                                                            .bg(theme.inset_bg)
                                                            .border_1()
                                                            .border_color(theme.border)
                                                            .text_size(px(9.5))
                                                            .text_color(theme.ink_secondary)
                                                            .child(format!(
                                                                "locus {}{}",
                                                                ex.locus_index + 1,
                                                                if ex.in_sidebar { " · sidebar" } else { "" }
                                                            )),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.5))
                                                .text_color(theme.ink_muted)
                                                .child(tpl.subtitle.clone()),
                                        ),
                                )
                                .child(if let Some(ex) = existing {
                                    let pid = ex.panel_id;
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.0))
                                        .flex_none()
                                        .child(mono_pill(
                                            format!("lr-sw-{}", idx),
                                            "Switch ↵",
                                            true,
                                            theme,
                                            move |w, cx| on_primary(OverlayAction::SwitchExisting(pid), w, cx),
                                        ))
                                        .child(mono_pill(
                                            format!("lr-sb-{}", idx),
                                            "To Sidebar ⌘↵",
                                            false,
                                            theme,
                                            move |w, cx| on_secondary(OverlayAction::MoveExistingToSidebar(pid), w, cx),
                                        ))
                                        .child(mono_pill(
                                            format!("lr-nl-{}", idx),
                                            "Locus ⇧↵",
                                            false,
                                            theme,
                                            move |w, cx| on_tertiary(OverlayAction::ExtractExistingToLocus(pid), w, cx),
                                        ))
                                } else {
                                    let k1 = tpl.key.clone();
                                    let k2 = tpl.key.clone();
                                    let k3 = tpl.key.clone();
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.0))
                                        .flex_none()
                                        .child(mono_pill(
                                            format!("lr-sb-{}", idx),
                                            if main_is_empty { "Main ↵" } else { "Sidebar ↵" },
                                            true,
                                            theme,
                                            move |w, cx| {
                                                let act = if main_is_empty {
                                                    OverlayAction::LaunchMain(k1.clone())
                                                } else {
                                                    OverlayAction::LaunchSidebar {
                                                        key: k1.clone(),
                                                        focus_sidebar: true,
                                                    }
                                                };
                                                on_primary(act, w, cx);
                                            },
                                        ))
                                        .child(mono_pill(
                                            format!("lr-pk-{}", idx),
                                            "Park ⌥↵",
                                            false,
                                            theme,
                                            move |w, cx| {
                                                on_secondary(
                                                    OverlayAction::LaunchSidebar {
                                                        key: k2.clone(),
                                                        focus_sidebar: false,
                                                    },
                                                    w,
                                                    cx,
                                                )
                                            },
                                        ))
                                        .child(mono_pill(
                                            format!("lr-nl-{}", idx),
                                            "New Locus ⌘↵",
                                            false,
                                            theme,
                                            move |w, cx| on_tertiary(OverlayAction::LaunchNewLocus(k3.clone()), w, cx),
                                        ))
                                })
                        })),
                )
                .child(
                    div()
                        .flex_none()
                        .h(px(30.0))
                        .px(px(16.0))
                        .bg(theme.inset_bg)
                        .border_t_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .text_size(px(10.5))
                        .text_color(theme.ink_muted)
                        .child("↵ switch/sidebar · ⌘↵ move existing to sidebar / new locus · ⌥↵ park in sidebar")
                        .child("Esc"),
                ),
        )
        .into_any_element()
}

pub fn render_context_inspector<F>(
    state: &ShellState,
    theme: &Theme,
    selection: &SharedSelection,
    on_action: F,
) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let close_cb = on_action.clone();
    let copy_cb = on_action.clone();
    let ctx = state.focused_context();

    div()
        .id("ctx-scrim")
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .flex()
        .items_center()
        .justify_center()
        .p(px(32.0))
        .on_click(move |_, window, cx| close_cb(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("ctx-sheet")
                .w(px(720.0))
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
                .on_click(|_, _, _| {})
                .child(
                    div()
                        .flex_none()
                        .px(px(22.0))
                        .py(px(16.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.ink_muted)
                                        .child("PANEL CONTEXT"),
                                )
                                .child(
                                    div()
                                        .text_size(px(24.0))
                                        .font_weight(FontWeight::LIGHT)
                                        .text_color(theme.ink)
                                        .child(
                                            ctx.as_ref()
                                                .map(|c| c.title.clone())
                                                .unwrap_or_else(|| "none".into()),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(mono_pill(
                                    "ctx-copy".into(),
                                    "Copy Markdown ⌘I",
                                    true,
                                    theme,
                                    move |w, cx| copy_cb(OverlayAction::CopyContextMarkdown, w, cx),
                                ))
                                .child({
                                    let cb = on_action.clone();
                                    mono_pill("ctx-esc".into(), "Esc", false, theme, move |w, cx| {
                                        cb(OverlayAction::Close, w, cx)
                                    })
                                }),
                        ),
                )
                .when_some(ctx, |this, c| {
                    this.child(
                        div()
                            .id("ctx-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p(px(22.0))
                            .flex()
                            .flex_col()
                            .gap(px(14.0))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .p(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(theme.inset_bg)
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(ctx_row("IDENTITY", c.key.display(), true, theme, selection))
                                    .child(ctx_row("KIND", c.kind_label.clone(), false, theme, selection))
                                    .child(ctx_row("ABOUT", c.about.clone(), false, theme, selection))
                                    .child(ctx_row("WIDTH", format!("{}/12u", c.width_units), true, theme, selection))
                                    .child(ctx_row(
                                        "PARENT",
                                        c.parent
                                            .as_ref()
                                            .map(|p| format!("{} ({})", p.title, p.key.display()))
                                            .unwrap_or_else(|| "none".into()),
                                        false,
                                        theme,
                                        selection,
                                    ))
                                    .child(ctx_row(
                                        "CHILD",
                                        c.child
                                            .as_ref()
                                            .map(|ch| {
                                                format!(
                                                    "{} ({}){}",
                                                    ch.title,
                                                    ch.key.display(),
                                                    if ch.is_preview { " [preview]" } else { "" }
                                                )
                                            })
                                            .unwrap_or_else(|| "none".into()),
                                        false,
                                        theme,
                                        selection,
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.ink_muted)
                                            .child(format!("SQL QUERIES ({})", c.sql_queries.len())),
                                    )
                                    .children(c.sql_queries.iter().enumerate().map(|(i, q)| {
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .rounded(px(8.0))
                                            .bg(theme.inset_bg)
                                            .p(px(11.0))
                                            .font_family(FONT_MONO)
                                            .text_size(px(11.5))
                                            .line_height(relative(1.5))
                                            .text_color(theme.ink)
                                            .child(SelectableText::new(
                                                format!("ctx-sql-{}", i),
                                                format!("-- {} ({} rows)\n{}", q.name, q.rows_returned, q.sql),
                                                selection.clone(),
                                                theme.text_selection_bg,
                                            ))
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.ink_muted)
                                            .child(format!("ACTIONS ({})", c.available_actions.len())),
                                    )
                                    .children(c.available_actions.iter().map(|a| {
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .rounded(px(6.0))
                                            .bg(theme.inset_bg)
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
                                                    .text_size(px(12.0))
                                                    .text_color(if a.tone == Tone::Alert {
                                                        theme.alert
                                                    } else {
                                                        theme.ink
                                                    })
                                                    .child(a.label.clone()),
                                            )
                                            .when_some(a.shortcut.clone(), |d, sc| {
                                                d.child(
                                                    div()
                                                        .flex_none()
                                                        .font_family(FONT_MONO)
                                                        .text_size(px(10.5))
                                                        .text_color(theme.ink_muted)
                                                        .child(sc),
                                                )
                                            })
                                    })),
                            ),
                    )
                }),
        )
        .into_any_element()
}

pub fn render_history_overlay<F>(state: &ShellState, theme: &Theme, on_action: F) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let close_cb = on_action.clone();
    let back_cb = on_action.clone();
    let fwd_cb = on_action.clone();
    let entries = state.history.entries();
    let cursor = state.history.cursor();

    div()
        .id("hist-scrim")
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .flex()
        .items_center()
        .justify_center()
        .p(px(32.0))
        .on_click(move |_, window, cx| close_cb(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("hist-sheet")
                .w(px(580.0))
                .h(px(520.0))
                .max_h_full()
                .rounded(px(14.0))
                .bg(theme.overlay_bg)
                .border_1()
                .border_color(theme.border_focused)
                .shadow(theme.overlay_shadow())
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_click(|_, _, _| {})
                .child(
                    div()
                        .flex_none()
                        .px(px(20.0))
                        .py(px(14.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(24.0))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(theme.ink)
                                .child("navigation history"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .child(mono_pill("hb".into(), "← ⌘[", false, theme, move |w, cx| {
                                    back_cb(OverlayAction::HistoryBack, w, cx)
                                }))
                                .child(mono_pill("hf".into(), "⌘] →", false, theme, move |w, cx| {
                                    fwd_cb(OverlayAction::HistoryForward, w, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .id("hist-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(10.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(entries.iter().enumerate().rev().map(|(idx, entry)| {
                            let is_cur = idx == cursor;
                            let is_future = idx > cursor;
                            let cb = on_action.clone();
                            div()
                                .id(SharedString::from(format!("hr-{}", idx)))
                                .px(px(10.0))
                                .py(px(7.5))
                                .rounded(px(7.0))
                                .bg(if is_cur {
                                    theme.cursor_bg
                                } else {
                                    gpui::transparent_black()
                                })
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover_bg))
                                .on_click(move |_, window, cx| {
                                    cb(OverlayAction::JumpHistory(idx), window, cx);
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            div()
                                                .flex_none()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .bg(if is_cur {
                                                    theme.ink
                                                } else {
                                                    theme.border_preview
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(13.0))
                                                .font_weight(if is_cur {
                                                    FontWeight::MEDIUM
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if is_future {
                                                    theme.ink_muted
                                                } else {
                                                    theme.ink
                                                })
                                                .truncate()
                                                .child(entry.title.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(theme.ink_muted)
                                        .flex_none()
                                        .child(format!(
                                            "{} · locus {}",
                                            entry.kind.label(),
                                            entry.locus_index + 1
                                        )),
                                )
                        })),
                ),
        )
        .into_any_element()
}

fn ctx_row(
    label: &str,
    value: String,
    mono: bool,
    theme: &Theme,
    selection: &SharedSelection,
) -> AnyElement {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(12.0))
        .child(
            div()
                .w(px(76.0))
                .flex_none()
                .pt(px(1.5))
                .truncate()
                .text_size(px(9.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.ink_muted)
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .when(mono, |d| d.font_family(FONT_MONO))
                .text_size(px(12.0))
                .line_height(relative(1.4))
                .text_color(theme.ink)
                .child(SelectableText::new(
                    format!("ctx-r-{}", label),
                    value,
                    selection.clone(),
                    theme.text_selection_bg,
                )),
        )
        .into_any_element()
}

fn mono_pill(
    id: String,
    label: &'static str,
    strong: bool,
    theme: &Theme,
    on_click: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .h(px(24.0))
        .px(px(9.0))
        .rounded(px(6.0))
        .bg(if strong { theme.ink } else { theme.inset_bg })
        .border_1()
        .border_color(if strong { theme.ink } else { theme.border })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if strong {
            theme.ink_inverse
        } else {
            theme.ink_secondary
        })
        .cursor_pointer()
        .hover(|s| s.opacity(0.8))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
        .into_any_element()
}

/// Power-user Help modal: global keybindings + direct launchers to System Panels
/// (Effects log, SQL Explorer, Agents, Context Inspector, Nav History, and future slots).
pub fn render_help_overlay<F>(
    state: &ShellState,
    theme: &Theme,
    scroll_handle: &ScrollHandle,
    on_action: F,
) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let close_scrim = on_action.clone();
    let close_btn = on_action.clone();

    let total_effects = state.effects.records().len();
    let failed_effects = state.effects.failed_count();
    let sql_count = state.store.sql_tables.len();
    let agent_count = state.store.agent_sessions.len();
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
    let open_ctx = on_action.clone();
    let open_hist = on_action.clone();

    div()
        .id("help-scrim")
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .p(px(28.0))
        .flex()
        .items_center()
        .justify_center()
        .on_click(move |_, window, cx| close_scrim(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("help-sheet")
                .w(px(840.0))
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
                .on_click(|_, _, _| {})
                // Header
                .child(
                    div()
                        .flex_none()
                        .px(px(22.0))
                        .py(px(15.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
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
                                        .text_size(px(24.0))
                                        .font_weight(FontWeight::LIGHT)
                                        .text_color(theme.ink)
                                        .child("help & system panels"),
                                ),
                        )
                        .child(mono_pill("help-close".into(), "Esc", false, theme, move |w, cx| {
                            close_btn(OverlayAction::Close, w, cx);
                        })),
                )
                // Scrollable two-column body: Global Keybindings (left) + System Panels (right)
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
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_row()
                                .items_start()
                                .gap(px(24.0))
                                // Left column: Global Keybindings
                                .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(16.0))
                                .child(help_section(
                                    "WORKSPACE & NAVIGATION",
                                    &[
                                        ("⌘O / ⌘0", "Overview grid zoom & DnD"),
                                        ("⌃Tab / ⌃⇧Tab", "Switch recent Locus (hold ⌃)"),
                                        ("⌘K", "Launcher (new locus or sidebar)"),
                                        ("⌘1 .. ⌘9", "Switch active Locus"),
                                        ("← → / h l", "Move focus Parent ↔ Child"),
                                        ("⌘[ / ⌘]", "Navigational History Back / Forward"),
                                        ("⌘Y", "Open Navigational History"),
                                        ("⌘W", "Close focused panel"),
                                        ("- / +", "Narrow / widen panel (4..12u)"),
                                    ],
                                    theme,
                                ))
                                .child(help_section(
                                    "RIGHT 1/3 SIDEBAR",
                                    &[
                                        ("⌘\\ / ⌘B", "Toggle right 1/3 sidebar"),
                                        ("⌘⇧\\", "Cross focus Main ↔ Sidebar"),
                                        ("⌘⌥↑ / ↓", "Cycle sidebar hierarchies"),
                                        ("⌘⌥1..9", "Jump to sidebar hierarchy"),
                                        ("⌘⇧S", "Move panel (+ children) to sidebar"),
                                        ("⌘⇧M", "Move panel (+ children) to main"),
                                        ("⌘⇧E", "Extract panel (+ children) to new locus"),
                                    ],
                                    theme,
                                ))
                                .child(help_section(
                                    "LISTS · EDITING · SYSTEM",
                                    &[
                                        ("/", "Filter list (@tag @not:tag search)"),
                                        ("↑ ↓ / j k", "Move cursor & update Preview"),
                                        ("Space", "Toggle mark on row (mark / unmark)"),
                                        ("⇧↑ / ⇧↓", "Range select / shrink back"),
                                        ("Esc / ⌘D", "Deselect all marks"),
                                        ("⌘A / ⇧⌘A", "Toggle mark all / clear marks"),
                                        ("Enter", "Open focused / edit text"),
                                        ("⌘Z / ⌘⇧Z", "Panel-local undo / redo"),
                                        ("⌘I / ⌘⇧I", "Copy / inspect Panel Context"),
                                        ("⌘⇧L", "Open Effects system panel"),
                                        ("? / ⌘/", "Toggle this Help modal"),
                                    ],
                                    theme,
                                )),
                        )
                        // Right column: System Panels
                        .child(
                            div()
                                .w(px(320.0))
                                .flex_none()
                                .pl(px(20.0))
                                .border_l_1()
                                .border_color(theme.border_subtle)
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
                                .child(system_panel_card(
                                    "sys-effects",
                                    "Effects",
                                    "All emitted side effects (mail, notes, files, clipboard, sync) with retry & payload inspector.",
                                    &effects_meta,
                                    failed_effects > 0,
                                    theme,
                                    vec![
                                        mono_pill(
                                            "hp-eff-sb".into(),
                                            "Sidebar",
                                            true,
                                            theme,
                                            move |w, cx| {
                                                open_effects_sb(
                                                    OverlayAction::OpenEffects { in_sidebar: true },
                                                    w,
                                                    cx,
                                                );
                                            },
                                        ),
                                        mono_pill(
                                            "hp-eff-nl".into(),
                                            "New Locus",
                                            false,
                                            theme,
                                            move |w, cx| {
                                                open_effects_nl(
                                                    OverlayAction::OpenEffects { in_sidebar: false },
                                                    w,
                                                    cx,
                                                );
                                            },
                                        ),
                                    ],
                                ))
                                .child(system_panel_card(
                                    "sys-sql",
                                    "SQL Explorer",
                                    "Local relational tables, schemas, and query rows.",
                                    &format!("{} tables", sql_count),
                                    false,
                                    theme,
                                    vec![
                                        mono_pill(
                                            "hp-sql-sb".into(),
                                            "Sidebar",
                                            false,
                                            theme,
                                            move |w, cx| {
                                                open_sql_sb(
                                                    OverlayAction::LaunchSidebar {
                                                        key: PanelKey::new("sql.tables", "local"),
                                                        focus_sidebar: true,
                                                    },
                                                    w,
                                                    cx,
                                                );
                                            },
                                        ),
                                        mono_pill(
                                            "hp-sql-nl".into(),
                                            "New Locus",
                                            false,
                                            theme,
                                            move |w, cx| {
                                                open_sql_nl(
                                                    OverlayAction::LaunchNewLocus(PanelKey::new(
                                                        "sql.tables",
                                                        "local",
                                                    )),
                                                    w,
                                                    cx,
                                                );
                                            },
                                        ),
                                    ],
                                ))
                                .child(system_panel_card(
                                    "sys-agents",
                                    "Agents",
                                    "Context-attached background sessions and transcripts.",
                                    &format!("{} sessions", agent_count),
                                    false,
                                    theme,
                                    vec![
                                        mono_pill(
                                            "hp-ag-sb".into(),
                                            "Sidebar",
                                            false,
                                            theme,
                                            move |w, cx| {
                                                open_agents_sb(
                                                    OverlayAction::LaunchSidebar {
                                                        key: PanelKey::new("agent.sessions", "all"),
                                                        focus_sidebar: true,
                                                    },
                                                    w,
                                                    cx,
                                                );
                                            },
                                        ),
                                        mono_pill(
                                            "hp-ag-nl".into(),
                                            "New Locus",
                                            false,
                                            theme,
                                            move |w, cx| {
                                                open_agents_nl(
                                                    OverlayAction::LaunchNewLocus(PanelKey::new(
                                                        "agent.sessions",
                                                        "all",
                                                    )),
                                                    w,
                                                    cx,
                                                );
                                            },
                                        ),
                                    ],
                                ))
                                .child(system_panel_card(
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
                                ))
                                .child(system_panel_card(
                                    "sys-hist",
                                    "Navigational History",
                                    "Linear timeline of opened, closed, and focused panels.",
                                    &format!("{} entries", history_count),
                                    false,
                                    theme,
                                    vec![mono_pill(
                                        "hp-hist-open".into(),
                                        "Open",
                                        false,
                                        theme,
                                        move |w, cx| {
                                            open_hist(OverlayAction::OpenHistory, w, cx);
                                        },
                                    )],
                                ))
                                .child(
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
                                ),
                        ),
                        ),
                ),
        )
        .into_any_element()
}

fn help_section(title: &'static str, rows: &[(&'static str, &'static str)], theme: &Theme) -> AnyElement {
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
                        .font_family(FONT_MONO)
                        .text_size(px(10.0))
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

/// macOS `Cmd+Tab`-style floating MRU Locus switcher HUD (`Ctrl+Tab` / `Ctrl+Shift+Tab`).
/// Stays visible while `Ctrl` is held; releasing `Ctrl` commits the highlighted Locus.
pub fn render_locus_switcher<F>(state: &ShellState, theme: &Theme, on_action: F) -> Option<AnyElement>
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let sw = state.locus_switcher.as_ref()?;
    let cancel_cb = on_action.clone();

    let cards: Vec<AnyElement> = sw
        .order
        .iter()
        .enumerate()
        .filter_map(|(i, &lid)| {
            let summary = state.locus_summary(lid)?;
            let is_sel = i == sw.selected;
            let click_cb = on_action.clone();
            let meta_right = match (summary.main_panel_units.len(), summary.sidebar_count) {
                (m, 0) => format!("{}p", m),
                (m, sb) => format!("{}p · {}sb", m, sb),
            };

            Some(
                div()
                    .id(SharedString::from(format!("lsw-card-{}", lid.0)))
                    .w(px(164.0))
                    .flex_none()
                    .p(px(11.0))
                    .rounded(px(11.0))
                    .bg(if is_sel {
                        theme.cursor_bg
                    } else {
                        theme.inset_bg
                    })
                    .border_2()
                    .border_color(if is_sel {
                        theme.border_focused
                    } else {
                        gpui::transparent_black()
                    })
                    .cursor_pointer()
                    .when(!is_sel, |d| d.hover(|s| s.bg(theme.hover_bg)))
                    .on_click(move |_, window, cx| {
                        click_cb(OverlayAction::CommitLocusSwitcher(lid), window, cx);
                    })
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    // Mini spatial schematic of the Locus (Main panels + optional Sidebar)
                    .child(
                        div()
                            .w_full()
                            .h(px(64.0))
                            .p(px(5.0))
                            .rounded(px(7.0))
                            .bg(theme.canvas)
                            .border_1()
                            .border_color(if is_sel {
                                theme.border_preview
                            } else {
                                theme.border_subtle
                            })
                            .flex()
                            .flex_row()
                            .gap(px(4.0))
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .flex()
                                    .flex_row()
                                    .gap(px(3.0))
                                    .children(summary.main_panel_units.iter().take(4).map(|&(u, focused)| {
                                        let weight = (u as f32).clamp(4.0, 12.0);
                                        div()
                                            .flex_grow()
                                            .flex_basis(px(weight * 4.0))
                                            .min_w(px(10.0))
                                            .h_full()
                                            .rounded(px(3.5))
                                            .bg(theme.panel_focused_bg)
                                            .border_1()
                                            .border_color(if focused {
                                                theme.border_focused
                                            } else {
                                                theme.border
                                            })
                                    })),
                            )
                            .when(summary.sidebar_open || summary.sidebar_count > 0, |row| {
                                row.child(
                                    div()
                                        .w(px(if summary.sidebar_open { 38.0 } else { 8.0 }))
                                        .flex_none()
                                        .h_full()
                                        .rounded(px(3.5))
                                        .bg(theme.sidebar_bg)
                                        .border_1()
                                        .border_color(theme.border_preview),
                                )
                            }),
                    )
                    // Main panel title
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .font_weight(if is_sel {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(theme.ink)
                            .child(summary.main_title),
                    )
                    // Locus number + counts
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(if is_sel { theme.ink } else { theme.keycap_bg })
                                    .font_family(FONT_MONO)
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_sel {
                                        theme.ink_inverse
                                    } else {
                                        theme.ink_secondary
                                    })
                                    .child(format!("⌘{}", summary.index + 1)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(FONT_MONO)
                                    .text_size(px(9.5))
                                    .text_color(theme.ink_muted)
                                    .child(meta_right),
                            ),
                    )
                    .into_any_element(),
            )
        })
        .collect();

    Some(
        div()
            .id("locus-switcher-scrim")
            .absolute()
            .inset_0()
            .bg(gpui::rgba(0x11111122))
            .p(px(28.0))
            .flex()
            .items_center()
            .justify_center()
            .on_click(move |_, window, cx| {
                cancel_cb(OverlayAction::CancelLocusSwitcher, window, cx);
            })
            .child(
                div()
                    .id("locus-switcher-hud")
                    .max_w_full()
                    .rounded(px(16.0))
                    .bg(theme.overlay_bg)
                    .border_1()
                    .border_color(theme.border_focused)
                    .shadow(theme.overlay_shadow())
                    .overflow_hidden()
                    .on_click(|_, _, _| {})
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .p(px(14.0))
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_center()
                            .gap(px(10.0))
                            .children(cards),
                    )
                    .child(
                        div()
                            .px(px(16.0))
                            .py(px(7.0))
                            .bg(theme.inset_bg)
                            .border_t_1()
                            .border_color(theme.border_subtle)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .gap(px(12.0))
                            .font_family(FONT_MONO)
                            .text_size(px(10.0))
                            .text_color(theme.ink_muted)
                            .child("Release ⌃ to switch · Tab / ⇧Tab cycle · ← → · Esc cancel"),
                    ),
            )
            .into_any_element(),
    )
}
