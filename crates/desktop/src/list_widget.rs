//! The single reusable GPUI ListView widget for Superapp v2.
//!
//! Renders `ListViewModel` identically across every collection in the OS:
//! - Inline search / `@tag` filter bar (`/` to focus) + clickable quick-tag pills
//! - Live `@` tag & value autocomplete dropdown
//! - Non-destructive filter error diagnostics
//! - Dedicated "MARKED · HIDDEN BY FILTER" band
//! - Rows with non-shifting left mark rail (touch/click/Space/Shift+Arrow/Cmd+A),
//!   cursor wash, retained-row pill, and automatic live Preview!

use gpui::{AnyElement, FontWeight, SharedString, Window, div, prelude::*, px};
use superapp_core::{ListViewModel, PanelId, ProjectedRow};

use crate::theme::{FONT_MONO, Theme};

#[derive(Clone, Debug)]
pub enum ListWidgetEvent {
    FocusFilter {
        panel_id: PanelId,
    },
    ClearFilter {
        panel_id: PanelId,
    },
    InsertTag {
        panel_id: PanelId,
        tag: String,
    },
    AcceptAutocomplete {
        panel_id: PanelId,
        index: usize,
    },
    ClickRow {
        panel_id: PanelId,
        row_key: String,
        shift_range: bool,
        open_focused: bool,
    },
    ToggleMark {
        panel_id: PanelId,
        row_key: String,
    },
    ClearMarks {
        panel_id: PanelId,
    },
}

pub fn render_list_view<F>(
    panel_id: PanelId,
    vm: &ListViewModel,
    is_panel_focused: bool,
    has_preview_child: bool,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(ListWidgetEvent, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let bid = format!("lv-p{}-{}", panel_id.0, vm.id);
    let focus_cb = on_event.clone();
    let clear_cb = on_event.clone();
    let clear_marks_cb = on_event.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        // 1. Search / Filter Input Bar
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .id(SharedString::from(format!("{}-filter-box", bid)))
                        .px(px(11.0))
                        .py(px(7.5))
                        .rounded(px(10.0))
                        .bg(theme.inset_bg)
                        .border_1()
                        .border_color(if vm.filter_focused && is_panel_focused {
                            theme.accent_primary
                        } else if !vm.filter_errors.is_empty() {
                            theme.accent_danger.opacity(0.6)
                        } else {
                            theme.border
                        })
                        .cursor_text()
                        .on_click(move |_, window, cx| {
                            focus_cb(ListWidgetEvent::FocusFilter { panel_id }, window, cx);
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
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
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(theme.keycap_bg)
                                        .border_1()
                                        .border_color(theme.keycap_border)
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.0))
                                        .text_color(if vm.filter_focused {
                                            theme.accent_primary
                                        } else {
                                            theme.ink_muted
                                        })
                                        .child("/"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_family(if vm.filter_text.contains('@') {
                                            FONT_MONO
                                        } else {
                                            crate::theme::FONT_SANS
                                        })
                                        .text_color(if vm.filter_text.is_empty() {
                                            theme.ink_muted
                                        } else {
                                            theme.ink
                                        })
                                        .child(if vm.filter_text.is_empty() {
                                            if vm.filter_focused && is_panel_focused {
                                                "▏".into()
                                            } else {
                                                vm.placeholder.clone()
                                            }
                                        } else if vm.filter_focused && is_panel_focused {
                                            format!("{}▏", vm.filter_text)
                                        } else {
                                            vm.filter_text.clone()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .flex_none()
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_family(FONT_MONO)
                                        .text_color(theme.ink_muted)
                                        .child(format!("{}/{}", vm.matched_count, vm.total_count)),
                                )
                                .when(!vm.filter_text.is_empty(), |this| {
                                    this.child(
                                        div()
                                            .id(SharedString::from(format!("{}-flt-clear", bid)))
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(5.0))
                                            .bg(theme.card_hover_bg)
                                            .text_size(px(10.5))
                                            .text_color(theme.ink_secondary)
                                            .cursor_pointer()
                                            .on_click(move |_, window, cx| {
                                                clear_cb(
                                                    ListWidgetEvent::ClearFilter { panel_id },
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .child("×"),
                                    )
                                }),
                        ),
                )
                // Quick-insert tag chips (tap-friendly on mobile, discoverable on desktop)
                .when(!vm.available_tags.is_empty(), |this| {
                    this.child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(5.0))
                            .children(vm.available_tags.iter().enumerate().map(|(ti, tag)| {
                                let cb = on_event.clone();
                                let tag_clone = tag.clone();
                                div()
                                    .id(SharedString::from(format!("{}-qtag-{}", bid, ti)))
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(theme.inset_bg)
                                    .border_1()
                                    .border_color(theme.border_subtle)
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.0))
                                    .text_color(theme.ink_secondary)
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(theme.accent_primary_soft)
                                            .text_color(theme.accent_primary)
                                    })
                                    .on_click(move |_, window, cx| {
                                        cb(
                                            ListWidgetEvent::InsertTag {
                                                panel_id,
                                                tag: tag_clone.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                                    .child(tag.clone())
                            }))
                            .when(vm.marked_count > 0, |row| {
                                row.child(
                                    div()
                                        .id(SharedString::from(format!("{}-marks-pill", bid)))
                                        .px(px(8.0))
                                        .py(px(2.0))
                                        .rounded_full()
                                        .bg(theme.accent_positive_soft)
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.accent_positive)
                                        .cursor_pointer()
                                        .on_click(move |_, window, cx| {
                                            clear_marks_cb(
                                                ListWidgetEvent::ClearMarks { panel_id },
                                                window,
                                                cx,
                                            );
                                        })
                                        .child(format!("{} marked ×", vm.marked_count)),
                                )
                            }),
                    )
                })
                // Inline autocomplete popover when typing `@`
                .when(!vm.autocomplete.is_empty() && vm.filter_focused, |this| {
                    this.child(
                        div()
                            .rounded(px(10.0))
                            .bg(theme.overlay_bg)
                            .border_1()
                            .border_color(theme.accent_primary.opacity(0.4))
                            .p(px(5.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .children(vm.autocomplete.iter().enumerate().map(|(ai, item)| {
                                let is_sel = ai == vm.autocomplete_selected;
                                let cb = on_event.clone();
                                div()
                                    .id(SharedString::from(format!("{}-ac-{}", bid, ai)))
                                    .px(px(9.0))
                                    .py(px(5.5))
                                    .rounded(px(7.0))
                                    .bg(if is_sel {
                                        theme.accent_primary_soft
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.card_hover_bg))
                                    .on_click(move |_, window, cx| {
                                        cb(
                                            ListWidgetEvent::AcceptAutocomplete {
                                                panel_id,
                                                index: ai,
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .font_family(FONT_MONO)
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.accent_primary)
                                            .child(item.display.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme.ink_muted)
                                            .truncate()
                                            .child(item.detail.clone()),
                                    )
                            })),
                    )
                })
                // Inline filter diagnostics (non-blocking)
                .when(!vm.filter_errors.is_empty(), |this| {
                    this.child(
                        div()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .bg(theme.accent_danger_soft)
                            .text_size(px(11.0))
                            .text_color(theme.accent_danger)
                            .child(vm.filter_errors.join(" · ")),
                    )
                }),
        )
        // 2. Hidden Marked Rows Band (marked items excluded by active filter still participate in batch verbs!)
        .when(!vm.hidden_marked.is_empty(), |this| {
            this.child(
                div()
                    .p(px(10.0))
                    .rounded(px(10.0))
                    .bg(theme.accent_positive_soft)
                    .border_1()
                    .border_color(theme.accent_positive.opacity(0.32))
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.accent_positive)
                                    .child(format!(
                                        "MARKED · HIDDEN BY FILTER ({})",
                                        vm.hidden_marked.len()
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(theme.ink_secondary)
                                    .child("Included in batch actions"),
                            ),
                    )
                    .children(vm.hidden_marked.iter().enumerate().map(|(hi, row)| {
                        let cb = on_event.clone();
                        let rk = row.key.clone();
                        div()
                            .id(SharedString::from(format!("{}-hm-{}", bid, hi)))
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(theme.panel_focused_bg.opacity(0.75))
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
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.ink)
                                    .child(row.title.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("{}-hm-unmark-{}", bid, hi)))
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .text_size(px(10.0))
                                    .text_color(theme.ink_muted)
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(theme.ink))
                                    .on_click(move |_, window, cx| {
                                        cb(
                                            ListWidgetEvent::ToggleMark {
                                                panel_id,
                                                row_key: rk.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                                    .child("unmark"),
                            )
                    })),
            )
        })
        // 3. Visible Rows
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .children(vm.rows.iter().enumerate().map(|(r_idx, row)| {
                    render_list_row(
                        panel_id,
                        &bid,
                        r_idx,
                        row,
                        is_panel_focused,
                        has_preview_child,
                        theme,
                        on_event.clone(),
                    )
                }))
                .when(vm.rows.is_empty(), |this| {
                    this.child(
                        div()
                            .py(px(28.0))
                            .px(px(14.0))
                            .rounded(px(10.0))
                            .bg(theme.inset_bg)
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.ink_secondary)
                                    .child("No matching items"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme.ink_muted)
                                    .child("Clear or relax the filter above to show all entries."),
                            ),
                    )
                }),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_list_row<F>(
    panel_id: PanelId,
    bid: &str,
    row_idx: usize,
    row: &ProjectedRow,
    is_panel_focused: bool,
    has_preview_child: bool,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(ListWidgetEvent, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let row_key = row.key.clone();
    let mark_key = row.key.clone();
    let click_cb = on_event.clone();
    let mark_cb = on_event;

    let row_bg = if row.is_cursor && is_panel_focused {
        theme.accent_primary_soft
    } else if row.is_marked {
        theme.accent_positive_soft.opacity(0.65)
    } else if row.is_cursor {
        theme.row_selected_bg
    } else {
        gpui::transparent_black()
    };

    div()
        .id(SharedString::from(format!("{}-r-{}", bid, row_idx)))
        .relative()
        .flex()
        .flex_row()
        .rounded(px(10.0))
        .bg(row_bg)
        .border_1()
        .border_color(if row.is_cursor && is_panel_focused {
            theme.accent_primary.opacity(0.35)
        } else if row.is_marked {
            theme.accent_positive.opacity(0.35)
        } else {
            gpui::transparent_black()
        })
        .hover(|s| s.bg(theme.card_hover_bg))
        // Non-shifting left mark rail + clickable/tappable checkbox circle
        .child(
            div()
                .id(SharedString::from(format!("{}-mk-{}", bid, row_idx)))
                .w(px(30.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .border_l_2()
                .border_color(if row.is_marked {
                    theme.accent_positive
                } else {
                    gpui::transparent_black()
                })
                .on_click(move |_, window, cx| {
                    mark_cb(
                        ListWidgetEvent::ToggleMark {
                            panel_id,
                            row_key: mark_key.clone(),
                        },
                        window,
                        cx,
                    );
                })
                .child(
                    div()
                        .w(px(15.0))
                        .h(px(15.0))
                        .rounded(px(4.5))
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(if row.is_marked {
                            theme.accent_positive
                        } else {
                            gpui::transparent_black()
                        })
                        .border_1()
                        .border_color(if row.is_marked {
                            theme.accent_positive
                        } else {
                            theme.border_strong.opacity(0.6)
                        })
                        .text_size(px(9.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.ink_on_accent)
                        .child(if row.is_marked { "✓" } else { "" }),
                ),
        )
        // Main clickable row content (click = select & live preview; double-click = open focused)
        .child(
            div()
                .id(SharedString::from(format!("{}-rc-{}", bid, row_idx)))
                .flex_1()
                .min_w_0()
                .pr(px(12.0))
                .py(px(9.0))
                .cursor_pointer()
                .on_click(move |ev, window, cx| {
                    let shift = match ev {
                        gpui::ClickEvent::Mouse(m) => m.down.modifiers.shift,
                        gpui::ClickEvent::Keyboard(_) => false,
                    };
                    click_cb(
                        ListWidgetEvent::ClickRow {
                            panel_id,
                            row_key: row_key.clone(),
                            shift_range: shift,
                            open_focused: ev.click_count() >= 2,
                        },
                        window,
                        cx,
                    );
                })
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .min_w_0()
                                .flex_1()
                                .when(row.unread, |this| {
                                    this.child(
                                        div()
                                            .w(px(6.5))
                                            .h(px(6.5))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(theme.accent_primary),
                                    )
                                })
                                .when(row.starred, |this| {
                                    this.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme.accent_preview)
                                            .child("★"),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(13.5))
                                        .font_weight(if row.unread || row.is_cursor {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(theme.ink)
                                        .child(row.title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .flex_none()
                                .when(row.is_retained, |this| {
                                    this.child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(theme.accent_warning_soft)
                                            .text_size(px(9.0))
                                            .text_color(theme.accent_warning)
                                            .child("retained"),
                                    )
                                })
                                .when(row.is_cursor && has_preview_child && is_panel_focused, |this| {
                                    this.child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(theme.accent_preview_soft)
                                            .text_size(px(9.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.accent_preview)
                                            .child("PRV"),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.ink_muted)
                                        .child(row.meta.clone()),
                                ),
                        ),
                )
                .child(
                    div()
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
                                .text_color(theme.ink_secondary)
                                .child(row.subtitle.clone()),
                        )
                        .when_some(row.badge.clone(), |this, (label, tone)| {
                            this.child(
                                div()
                                    .flex_none()
                                    .px(px(7.0))
                                    .py(px(1.5))
                                    .rounded_full()
                                    .bg(theme.tone_soft_bg(tone))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.tone_fg(tone))
                                    .child(label),
                            )
                        }),
                ),
        )
        .into_any_element()
}
