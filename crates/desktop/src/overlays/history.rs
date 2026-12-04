//! `⌘Y` Navigational History timeline sheet (independent from panel-local undo).

use gpui::{AnyElement, FontWeight, ScrollHandle, SharedString, Window, div, prelude::*, px};
use superapp_core::ShellState;

use crate::theme::{FONT_MONO, Theme};

use super::{OverlayAction, mono_pill};

pub fn render_history_overlay<F>(
    state: &ShellState,
    theme: &Theme,
    selected_row: usize,
    scroll_handle: &ScrollHandle,
    on_action: F,
) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let close_cb = on_action.clone();
    let back_cb = on_action.clone();
    let fwd_cb = on_action.clone();
    let entries = state.history.entries();
    let cursor = state.history.cursor();
    let total = entries.len();
    let sel = selected_row.min(total.saturating_sub(1));

    div()
        .id("hist-scrim")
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
                .id("hist-sheet")
                .w(px(580.0))
                .max_w_full()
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
                .on_click(|_, _, cx| cx.stop_propagation())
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
                        .gap(px(10.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(24.0))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(theme.ink)
                                .child("navigation history"),
                        )
                        .child(
                            div()
                                .flex_none()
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
                        .track_scroll(scroll_handle)
                        .p(px(10.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(entries.iter().enumerate().rev().enumerate().map(
                            |(row_idx, (idx, entry))| {
                                let is_cur = idx == cursor;
                                let is_sel = row_idx == sel;
                                let is_future = idx > cursor;
                                let cb = on_action.clone();
                                div()
                                    .id(SharedString::from(format!("hr-{}", entry.seq)))
                                    .px(px(10.0))
                                    .py(px(7.5))
                                    .rounded(px(7.0))
                                    .bg(if is_sel {
                                        theme.cursor_bg
                                    } else if is_cur {
                                        theme.inset_bg
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .border_1()
                                    .border_color(if is_sel {
                                        theme.border_focused
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .cursor_pointer()
                                    .when(!is_sel, |d| d.hover(|s| s.bg(theme.hover_bg)))
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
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
                                                        theme.signal
                                                    } else {
                                                        theme.border_preview
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_size(px(13.0))
                                                    .font_weight(if is_cur || is_sel {
                                                        FontWeight::MEDIUM
                                                    } else {
                                                        FontWeight::NORMAL
                                                    })
                                                    .text_color(if is_future && !is_sel {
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
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .flex_none()
                                            .when(is_cur, |d| {
                                                d.child(
                                                    div()
                                                        .px(px(5.0))
                                                        .py(px(1.0))
                                                        .rounded(px(4.0))
                                                        .bg(theme.ink)
                                                        .font_family(FONT_MONO)
                                                        .text_size(px(9.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.ink_inverse)
                                                        .child("NOW"),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme.ink_muted)
                                                    .child(format!(
                                                        "{} · locus {}",
                                                        entry.kind.label(),
                                                        entry.locus_index + 1
                                                    )),
                                            ),
                                    )
                            },
                        )),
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
                        .gap(px(8.0))
                        .text_size(px(10.5))
                        .text_color(theme.ink_muted)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child("↑↓ / j k select · ⏎ jump · ← / → back / forward"),
                        )
                        .child(div().flex_none().child("Esc")),
                ),
        )
        .into_any_element()
}
