//! `⌃Tab` MRU Locus Switcher typographic strip + live GPU-scaled preview HUD.

use gpui::{AnyElement, FontWeight, SharedString, Window, div, prelude::*, px};
use superapp_core::ShellState;

use crate::theme::{FONT_KEYCAP, FONT_MONO, Theme};

use super::OverlayAction;

/// macOS `Cmd+Tab`-style floating MRU Locus switcher HUD (`Ctrl+Tab` / `Ctrl+Shift+Tab`).
/// - Quick single `Ctrl+Tab` (< 180ms) switches instantly with ZERO HUD flash.
/// - Holding `Ctrl` (or pressing a 2nd `Tab`) reveals this pure-typographic main-title strip
///   with a full-ratio live GPU-scaled preview of the currently highlighted Locus below it.
pub fn render_locus_switcher<F>(
    state: &ShellState,
    theme: &Theme,
    live_preview: Option<(AnyElement, f32, f32)>,
    on_action: F,
) -> Option<AnyElement>
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let sw = state.locus_switcher.as_ref()?;
    let cancel_cb = on_action.clone();
    let selected_lid = sw.order.get(sw.selected).copied();
    let preview_click_cb = on_action.clone();

    let pills: Vec<AnyElement> = sw
        .order
        .iter()
        .enumerate()
        .filter_map(|(i, &lid)| {
            let summary = state.locus_summary(lid)?;
            let is_sel = i == sw.selected;
            let click_cb = on_action.clone();
            let hover_cb = on_action.clone();
            let meta_right = match (summary.main_panel_units.len(), summary.sidebar_count) {
                (m, 0) => format!("{}p", m),
                (m, sb) => format!("{}p·{}sb", m, sb),
            };
            let idx_label = if summary.index < 9 {
                format!("{}", summary.index + 1)
            } else {
                format!("#{}", summary.index + 1)
            };

            Some(
                div()
                    .id(SharedString::from(format!("lsw-pill-{}", lid.0)))
                    .max_w(px(230.0))
                    .flex_none()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(9.0))
                    .bg(if is_sel { theme.ink } else { theme.inset_bg })
                    .border_1()
                    .border_color(if is_sel {
                        theme.ink
                    } else {
                        theme.border_subtle
                    })
                    .cursor_pointer()
                    .when(!is_sel, |d| {
                        d.hover(|s| s.bg(theme.cursor_bg).border_color(theme.border))
                            .on_mouse_move(move |_, window, cx| {
                                hover_cb(OverlayAction::HoverLocusSwitcher(lid), window, cx);
                            })
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        click_cb(OverlayAction::CommitLocusSwitcher(lid), window, cx);
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_none()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(if is_sel {
                                theme.ink_inverse.opacity(0.16)
                            } else {
                                theme.keycap_bg
                            })
                            .font_family(FONT_KEYCAP)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_sel {
                                theme.ink_inverse
                            } else {
                                theme.ink_secondary
                            })
                            .child(idx_label),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.5))
                            .font_weight(if is_sel {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_sel {
                                theme.ink_inverse
                            } else {
                                theme.ink
                            })
                            .child(summary.main_title),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(FONT_MONO)
                            .text_size(px(9.5))
                            .text_color(if is_sel {
                                theme.ink_inverse.opacity(0.68)
                            } else {
                                theme.ink_muted
                            })
                            .child(meta_right),
                    )
                    .into_any_element(),
            )
        })
        .collect();

    Some(
        div()
            .id("locus-switcher-scrim")
            .occlude()
            .absolute()
            .inset_0()
            .bg(theme.switcher_border_subtle)
            .p(px(28.0))
            .flex()
            .items_center()
            .justify_center()
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cancel_cb(OverlayAction::CancelLocusSwitcher, window, cx);
            })
            .child(
                div()
                    .id("locus-switcher-hud")
                    .max_w_full()
                    .max_h_full()
                    .rounded(px(16.0))
                    .bg(theme.overlay_bg)
                    .border_1()
                    .border_color(theme.border_focused)
                    .shadow(theme.overlay_shadow())
                    .overflow_hidden()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .w_full()
                            .px(px(16.0))
                            .py(px(12.0))
                            .border_b_1()
                            .border_color(theme.border_subtle)
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_center()
                            .gap(px(8.0))
                            .children(pills),
                    )
                    .when_some(live_preview, |hud, (preview_el, pw, ph)| {
                        let preview_click_cb = preview_click_cb.clone();
                        hud.child(
                            div()
                                .p(px(14.0))
                                .bg(theme.canvas)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    div()
                                        .id("locus-switcher-preview")
                                        .relative()
                                        .w(px(pw))
                                        .h(px(ph))
                                        .rounded(px(10.0))
                                        .border_1()
                                        .border_color(theme.border_preview)
                                        .bg(theme.canvas)
                                        .overflow_hidden()
                                        .cursor_pointer()
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            if let Some(lid) = selected_lid {
                                                preview_click_cb(
                                                    OverlayAction::CommitLocusSwitcher(lid),
                                                    window,
                                                    cx,
                                                );
                                            }
                                        })
                                        .child(preview_el),
                                ),
                        )
                    })
                    .child(
                        div()
                            .w_full()
                            .px(px(16.0))
                            .py(px(7.0))
                            .bg(theme.inset_bg)
                            .border_t_1()
                            .border_color(theme.border_subtle)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .font_family(FONT_KEYCAP)
                            .text_size(px(10.5))
                            .text_color(theme.ink_muted)
                            .child("Release ⌃ to switch · Tab / ` / ⇧Tab · H / L · 1–9 · Esc cancel"),
                    ),
            )
            .into_any_element(),
    )
}
