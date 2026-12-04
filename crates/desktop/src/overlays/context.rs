//! `⇧⌘I` Panel Context inspector overlay with selectable SQL queries and Markdown copy.

use gpui::{AnyElement, FontWeight, ScrollHandle, Window, div, prelude::*, px, relative};
use superapp_core::{ShellState, Tone};

use crate::selectable::{SelectableText, SharedSelection};
use crate::theme::{FONT_KEYCAP, FONT_MONO, Theme};

use super::{OverlayAction, mono_pill};

pub fn render_context_inspector<F>(
    state: &ShellState,
    theme: &Theme,
    selection: &SharedSelection,
    scroll_handle: &ScrollHandle,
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
        .occlude()
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .flex()
        .items_center()
        .justify_center()
        .p(px(32.0))
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| close_cb(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("ctx-sheet")
                .w(px(720.0))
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
                        .py(px(16.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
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
                                        .child("PANEL CONTEXT"),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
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
                                .flex_none()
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
                    this.child({
                        let mut scroll_div = div()
                            .id("ctx-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(scroll_handle)
                            .p(px(22.0))
                            .flex()
                            .flex_col()
                            .gap(px(14.0));
                        scroll_div.style().restrict_scroll_to_axis = Some(true);
                        scroll_div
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
                                                        .font_family(FONT_KEYCAP)
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.ink_muted)
                                                        .child(sc),
                                                )
                                            })
                                    })),
                            )
                    })
                }),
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
