//! `⌘K` Command Launcher overlay for opening or relocating panels into Main, Sidebar, or New Locus.

use std::ops::Range;

use gpui::{
    AnyElement, FontWeight, HighlightStyle, ScrollHandle, SharedString, StyledText, Window, div,
    prelude::*, px,
};
use superapp_core::{LauncherItem, ShellState, fuzzy_match_ranges};

use crate::text_input::{EditableText, SharedCursor};
use crate::theme::{FONT_MONO, Theme};

use super::{OverlayAction, mono_pill};

/// Precomputed Launcher row + fuzzy highlight byte ranges cached across mouse moves, hover
/// updates, cursor blinks, and arrow navigation.
#[derive(Clone, Debug)]
pub struct CachedLauncherRow {
    pub item: LauncherItem,
    pub title_hits: Vec<Range<usize>>,
    pub sub_hits: Vec<Range<usize>>,
}

pub fn build_cached_launcher_rows(state: &ShellState) -> Vec<CachedLauncherRow> {
    let results = state.launcher_results();
    let query_trimmed = state.launcher_query.trim();
    results
        .into_iter()
        .map(|item| {
            let title_hits = if query_trimmed.is_empty() {
                Vec::new()
            } else {
                fuzzy_match_ranges(query_trimmed, &item.template.title)
            };
            let sub_hits = if title_hits.is_empty() && !query_trimmed.is_empty() {
                fuzzy_match_ranges(query_trimmed, &item.template.subtitle)
            } else {
                Vec::new()
            };
            CachedLauncherRow {
                item,
                title_hits,
                sub_hits,
            }
        })
        .collect()
}

pub fn render_launcher<F>(
    state: &ShellState,
    cached_rows: &[CachedLauncherRow],
    theme: &Theme,
    launcher_cursor: &SharedCursor,
    scroll_handle: &ScrollHandle,
    on_action: F,
) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let results_empty = cached_rows.is_empty();
    let query_trimmed = state.launcher_query.trim();
    let sel = state
        .launcher_selected
        .min(cached_rows.len().saturating_sub(1));
    let main_is_empty = state.current_locus().main.is_empty();
    let close_cb = on_action.clone();

    div()
        .id("launcher-scrim")
        .occlude()
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .flex()
        .items_start()
        .justify_center()
        .px(px(24.0))
        .pt(px(80.0))
        .pb(px(24.0))
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| close_cb(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("launcher-sheet")
                .w(px(680.0))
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
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(theme.ink)
                                .child(EditableText::new(
                                    "launcher-query-input",
                                    state.launcher_query.clone(),
                                    Some("launch or relocate panel...".into()),
                                    launcher_cursor.clone(),
                                    true,
                                    theme.text_selection_bg,
                                    theme.ink,
                                    theme.ink_muted,
                                )),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.0))
                                .font_family(FONT_MONO)
                                .text_color(theme.ink_muted)
                                .child(format!("{}", cached_rows.len())),
                        ),
                )
                .child(
                    div()
                        .id("launcher-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(scroll_handle)
                        .p(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(cached_rows.iter().enumerate().map(|(idx, row)| {
                            let is_sel = idx == sel;
                            let tpl = &row.item.template;
                            let existing = &row.item.existing;
                            let title_hits = &row.title_hits;
                            let sub_hits = &row.sub_hits;
                            let on_row = on_action.clone();
                            let on_primary = on_action.clone();
                            let on_secondary = on_action.clone();
                            let on_tertiary = on_action.clone();
                            let row_existing_pid = existing.as_ref().map(|e| e.panel_id);
                            let row_tpl_key = tpl.key.clone();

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
                                .cursor_pointer()
                                .when(!is_sel, |d| d.hover(|s| s.bg(theme.hover_bg)))
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    let act = if let Some(pid) = row_existing_pid {
                                        OverlayAction::SwitchExisting(pid)
                                    } else {
                                        OverlayAction::LaunchNewLocus(row_tpl_key.clone())
                                    };
                                    on_row(act, window, cx);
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
                                                .child(if title_hits.is_empty() {
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(13.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.ink)
                                                        .child(tpl.title.clone())
                                                        .into_any_element()
                                                } else {
                                                    let hl = HighlightStyle {
                                                        color: Some(theme.ink),
                                                        font_weight: Some(FontWeight::SEMIBOLD),
                                                        ..Default::default()
                                                    };
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(13.5))
                                                        .font_weight(FontWeight::NORMAL)
                                                        .text_color(theme.ink_secondary)
                                                        .child(
                                                            StyledText::new(tpl.title.clone())
                                                                .with_highlights(
                                                                    title_hits
                                                                        .iter()
                                                                        .cloned()
                                                                        .map(move |r| (r, hl)),
                                                                ),
                                                        )
                                                        .into_any_element()
                                                })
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
                                                                if ex.in_sidebar {
                                                                    " · sidebar"
                                                                } else {
                                                                    ""
                                                                }
                                                            )),
                                                    )
                                                }),
                                        )
                                        .child(if sub_hits.is_empty() {
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.5))
                                                .text_color(theme.ink_muted)
                                                .child(tpl.subtitle.clone())
                                                .into_any_element()
                                        } else {
                                            let hl = HighlightStyle {
                                                color: Some(theme.ink_secondary),
                                                font_weight: Some(FontWeight::MEDIUM),
                                                ..Default::default()
                                            };
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.5))
                                                .text_color(theme.ink_muted)
                                                .child(
                                                    StyledText::new(tpl.subtitle.clone())
                                                        .with_highlights(
                                                            sub_hits
                                                                .iter()
                                                                .cloned()
                                                                .map(move |r| (r, hl)),
                                                        ),
                                                )
                                                .into_any_element()
                                        }),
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
                                            "Switch ⏎",
                                            true,
                                            theme,
                                            move |w, cx| {
                                                on_primary(OverlayAction::SwitchExisting(pid), w, cx)
                                            },
                                        ))
                                        .child(mono_pill(
                                            format!("lr-sb-{}", idx),
                                            "To Sidebar ⌘⏎",
                                            false,
                                            theme,
                                            move |w, cx| {
                                                on_secondary(
                                                    OverlayAction::MoveExistingToSidebar(pid),
                                                    w,
                                                    cx,
                                                )
                                            },
                                        ))
                                        .child(mono_pill(
                                            format!("lr-nl-{}", idx),
                                            "Locus ⇧⏎",
                                            false,
                                            theme,
                                            move |w, cx| {
                                                on_tertiary(
                                                    OverlayAction::ExtractExistingToLocus(pid),
                                                    w,
                                                    cx,
                                                )
                                            },
                                        ))
                                } else {
                                    let k1 = tpl.key.clone();
                                    let k2 = tpl.key.clone();
                                    let k3 = tpl.key.clone();
                                    let k_main = tpl.key.clone();
                                    let on_main = on_action.clone();
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.0))
                                        .flex_none()
                                        .child(mono_pill(
                                            format!("lr-nl-{}", idx),
                                            "New Locus ⏎",
                                            true,
                                            theme,
                                            move |w, cx| {
                                                on_primary(
                                                    OverlayAction::LaunchNewLocus(k1.clone()),
                                                    w,
                                                    cx,
                                                )
                                            },
                                        ))
                                        .child(mono_pill(
                                            format!("lr-sb-{}", idx),
                                            "Sidebar ⌘⏎",
                                            false,
                                            theme,
                                            move |w, cx| {
                                                on_secondary(
                                                    OverlayAction::LaunchSidebar {
                                                        key: k2.clone(),
                                                        focus_sidebar: true,
                                                    },
                                                    w,
                                                    cx,
                                                )
                                            },
                                        ))
                                        .child(mono_pill(
                                            format!("lr-pk-{}", idx),
                                            "Park ⌥⏎",
                                            false,
                                            theme,
                                            move |w, cx| {
                                                on_tertiary(
                                                    OverlayAction::LaunchSidebar {
                                                        key: k3.clone(),
                                                        focus_sidebar: false,
                                                    },
                                                    w,
                                                    cx,
                                                )
                                            },
                                        ))
                                        .when(main_is_empty, |row| {
                                            row.child(mono_pill(
                                                format!("lr-mn-{}", idx),
                                                "Main ⇧⏎",
                                                false,
                                                theme,
                                                move |w, cx| {
                                                    on_main(
                                                        OverlayAction::LaunchMain(k_main.clone()),
                                                        w,
                                                        cx,
                                                    )
                                                },
                                            ))
                                        })
                                })
                        }))
                        .when(results_empty, |list| {
                            list.child(
                                div()
                                    .w_full()
                                    .py(px(40.0))
                                    .px(px(16.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(13.0))
                                    .text_color(theme.ink_muted)
                                    .child(if query_trimmed.is_empty() {
                                        "No panels available".to_string()
                                    } else {
                                        format!("No panels matching \"{}\"", query_trimmed)
                                    }),
                            )
                        }),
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
                                .child("⏎ switch / new locus · ⌘⏎ sidebar · ⇧⏎ extract · ⌥⏎ park"),
                        )
                        .child(div().flex_none().child("Esc")),
                ),
        )
        .into_any_element()
}
