//! The single reusable GPUI ListView brick renderer.
//!
//! - True monochrome design (no checkbox column clutter!)
//! - Multi-selection marks show as a crisp 3px solid ink bar inside left padding
//! - Unifies standard lists, checkable task lists, and multi-column SQL tables
//! - Inline `/` filter bar with `@` autocomplete and non-blocking diagnostics
//! - Dedicated "MARKED · HIDDEN BY FILTER" band

use gpui::{AnyElement, FontWeight, SharedString, Window, div, prelude::*, px};
use superapp_core::{ListViewModel, PanelId, ProjectedRow, Tone};

use crate::theme::{FONT_MONO, FONT_SANS, Theme};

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
        cmd_toggle: bool,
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

#[allow(clippy::too_many_arguments)]
pub fn render_list_view<F>(
    panel_id: PanelId,
    vm: &ListViewModel,
    is_panel_focused: bool,
    has_preview_child: bool,
    interactive: bool,
    allow_hover: bool,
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
    let is_tabular = !vm.columns.is_empty();

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(8.0))
        // 1. Minimal Monochrome Filter Bar
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .id(SharedString::from(format!("{}-filter", bid)))
                        .h(px(32.0))
                        .px(px(10.0))
                        .rounded(px(8.0))
                        .bg(theme.inset_bg)
                        .border_1()
                        .border_color(if !vm.filter_errors.is_empty() {
                            theme.alert
                        } else if vm.filter_focused && is_panel_focused {
                            theme.border_focused
                        } else {
                            theme.border_subtle
                        })
                        .when(interactive, |d| {
                            d.cursor_text().on_click(move |_, window, cx| {
                                focus_cb(ListWidgetEvent::FocusFilter { panel_id }, window, cx);
                            })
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
                                        .text_size(px(11.0))
                                        .font_family(FONT_MONO)
                                        .text_color(if vm.filter_focused {
                                            theme.ink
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
                                            FONT_SANS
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
                                .when(vm.marked_count > 0, |this| {
                                    this.child(
                                        div()
                                            .id(SharedString::from(format!("{}-mk-cnt", bid)))
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(theme.ink)
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.ink_inverse)
                                            .when(interactive, |d| {
                                                d.cursor_pointer().on_click(move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    clear_marks_cb(
                                                        ListWidgetEvent::ClearMarks { panel_id },
                                                        window,
                                                        cx,
                                                    );
                                                })
                                            })
                                            .child(format!("{} marked · Esc ×", vm.marked_count)),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_family(FONT_MONO)
                                        .text_color(theme.ink_muted)
                                        .child(format!("{}/{}", vm.matched_count, vm.total_count)),
                                )
                                .when(interactive && !vm.filter_text.is_empty(), |this| {
                                    this.child(
                                        div()
                                            .id(SharedString::from(format!("{}-flt-clr", bid)))
                                            .px(px(4.0))
                                            .text_size(px(11.0))
                                            .text_color(theme.ink_secondary)
                                            .cursor_pointer()
                                            .hover(|s| s.text_color(theme.ink))
                                            .on_click(move |_, window, cx| {
                                                cx.stop_propagation();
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
                // Tag chips (visible when filter is focused or active, keeping resting state ultra-clean)
                .when(
                    interactive
                        && !vm.available_tags.is_empty()
                        && ((vm.filter_focused && is_panel_focused) || !vm.filter_text.is_empty()),
                    |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.0))
                                .children(vm.available_tags.iter().enumerate().map(|(ti, tag)| {
                                    let cb = on_event.clone();
                                    let tag_clone = tag.clone();
                                    div()
                                        .id(SharedString::from(format!("{}-qt-{}", bid, ti)))
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(5.0))
                                        .bg(theme.inset_bg)
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.0))
                                        .text_color(theme.ink_secondary)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.cursor_bg).text_color(theme.ink))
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
                                })),
                        )
                    },
                )
                // Inline `@` autocomplete box
                .when(
                    interactive
                        && !vm.autocomplete.is_empty()
                        && vm.filter_focused
                        && is_panel_focused,
                    |this| {
                    this.child(
                        div()
                            .rounded(px(8.0))
                            .bg(theme.panel_focused_bg)
                            .border_1()
                            .border_color(theme.border_focused)
                            .p(px(4.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .children(vm.autocomplete.iter().enumerate().map(|(ai, item)| {
                                let is_sel = ai == vm.autocomplete_selected;
                                let cb = on_event.clone();
                                div()
                                    .id(SharedString::from(format!("{}-ac-{}", bid, ai)))
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(5.0))
                                    .bg(if is_sel {
                                        theme.cursor_bg
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .cursor_pointer()
                                    .when(!is_sel, |d| d.hover(|s| s.bg(theme.hover_bg)))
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
                                            .flex_none()
                                            .font_family(FONT_MONO)
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.ink)
                                            .child(item.display.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(11.0))
                                            .text_color(theme.ink_muted)
                                            .truncate()
                                            .child(item.detail.clone()),
                                    )
                            })),
                    )
                })
                // Filter syntax diagnostics (surgical Vermilion alert)
                .when(!vm.filter_errors.is_empty(), |this| {
                    this.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(theme.alert_soft)
                            .text_size(px(11.0))
                            .text_color(theme.alert)
                            .child(vm.filter_errors.join(" · ")),
                    )
                }),
        )
        // 2. Hidden Marked Rows Band (pure monochrome, high clarity)
        .when(!vm.hidden_marked.is_empty(), |this| {
            this.child(
                div()
                    .p(px(9.0))
                    .rounded(px(8.0))
                    .bg(theme.inset_bg)
                    .border_l_2()
                    .border_color(theme.ink)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_secondary)
                            .child(format!("MARKED · HIDDEN ({})", vm.hidden_marked.len())),
                    )
                    .children(vm.hidden_marked.iter().enumerate().map(|(hi, row)| {
                        let cb = on_event.clone();
                        let rk = row.key.clone();
                        div()
                            .id(SharedString::from(format!("{}-hm-{}", bid, hi)))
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
                                    .text_color(theme.ink)
                                    .child(row.title.clone()),
                            )
                            .when(interactive, |d| {
                                d.child(
                                    div()
                                        .id(SharedString::from(format!("{}-hmu-{}", bid, hi)))
                                        .text_size(px(10.5))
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
                                        .child("×"),
                                )
                            })
                    })),
            )
        })
        // 3. Optional Tabular Column Header (when used as a SQL/Data Table)
        .when(is_tabular, |this| {
            this.child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .flex_row()
                    .items_center()
                    .pl(px(15.0))
                    .pr(px(10.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .gap(px(8.0))
                    .children(vm.columns.iter().enumerate().map(|(c_idx, col)| {
                        div()
                            .when(c_idx == 2, |c| c.flex_grow().flex_basis(px(120.0)).min_w_0())
                            .when(c_idx != 2, |c| c.flex_1().min_w_0())
                            .truncate()
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_muted)
                            .child(col.to_uppercase())
                    })),
            )
        })
        // 4. Rows (NO checkboxes — 3px solid monochrome left mark rail!)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(vm.rows.iter().map(|row| {
                    if is_tabular {
                        render_tabular_row(
                            panel_id,
                            &bid,
                            row,
                            is_panel_focused,
                            interactive,
                            allow_hover,
                            theme,
                            on_event.clone(),
                        )
                    } else {
                        render_standard_row(
                            panel_id,
                            &bid,
                            row,
                            is_panel_focused,
                            has_preview_child,
                            interactive,
                            allow_hover,
                            theme,
                            on_event.clone(),
                        )
                    }
                }))
                .when(vm.rows.is_empty(), |this| {
                    this.child(
                        div()
                            .py(px(22.0))
                            .text_size(px(12.5))
                            .text_color(theme.ink_muted)
                            .text_center()
                            .child("No matching items"),
                    )
                }),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_standard_row<F>(
    panel_id: PanelId,
    bid: &str,
    row: &ProjectedRow,
    is_panel_focused: bool,
    has_preview_child: bool,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(ListWidgetEvent, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let row_key = row.key.clone();
    let row_bg = if row.is_marked {
        theme.marked_bg
    } else if row.is_cursor && is_panel_focused {
        theme.cursor_bg
    } else if row.is_cursor {
        theme.inset_bg
    } else {
        gpui::transparent_black()
    };
    let row_border = if row.is_marked && row.is_cursor && is_panel_focused {
        theme.ink.opacity(0.30)
    } else {
        gpui::transparent_black()
    };

    div()
        .id(SharedString::from(format!("{}-r-{}", bid, row.key)))
        .flex()
        .flex_row()
        .items_center()
        .rounded(px(8.0))
        .border_1()
        .border_color(row_border)
        .bg(row_bg)
        .when(interactive, |d| {
            d.when(allow_hover && !row.is_cursor && !row.is_marked, |d| {
                d.hover(|s| s.bg(theme.hover_bg))
            })
            .cursor_pointer()
            .on_click(move |ev, window, cx| {
                let (shift, cmd) = match ev {
                    gpui::ClickEvent::Mouse(m) => {
                        (m.down.modifiers.shift, m.down.modifiers.platform)
                    }
                    gpui::ClickEvent::Keyboard(_) => (false, false),
                };
                on_event(
                    ListWidgetEvent::ClickRow {
                        panel_id,
                        row_key: row_key.clone(),
                        shift_range: shift,
                        cmd_toggle: cmd,
                        open_focused: ev.click_count() >= 2,
                    },
                    window,
                    cx,
                );
            })
        })
        // Crisp 3px monochrome mark rail inside left margin (zero text shift, zero checkbox!)
        .child(
            div()
                .w(px(3.0))
                .h(px(28.0))
                .ml(px(4.0))
                .mr(px(8.0))
                .rounded_full()
                .flex_none()
                .bg(if row.is_marked {
                    theme.ink
                } else {
                    gpui::transparent_black()
                }),
        )
        // Row content
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pr(px(10.0))
                .py(px(8.5))
                .flex()
                .flex_col()
                .gap(px(2.5))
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
                                // Optional task completion glyph (for Milestone checklist items)
                                .when_some(row.checked, |this, done| {
                                    this.child(
                                        div()
                                            .flex_none()
                                            .font_family(FONT_MONO)
                                            .text_size(px(11.0))
                                            .text_color(if done {
                                                theme.ink
                                            } else {
                                                theme.ink_muted
                                            })
                                            .child(if done { "✓" } else { "○" }),
                                    )
                                })
                                // Surgical Signal dot ONLY for unread items
                                .when(row.unread, |this| {
                                    this.child(
                                        div()
                                            .w(px(5.5))
                                            .h(px(5.5))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(theme.signal),
                                    )
                                })
                                .when(row.starred, |this| {
                                    this.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(10.5))
                                            .text_color(theme.ink)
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
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if row.checked == Some(true) {
                                            theme.ink_muted
                                        } else {
                                            theme.ink
                                        })
                                        .when(row.checked == Some(true), |t| t.line_through())
                                        .child(row.title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .flex_none()
                                .when(row.is_retained, |this| {
                                    this.child(
                                        div()
                                            .text_size(px(9.5))
                                            .text_color(theme.ink_muted)
                                            .child("retained"),
                                    )
                                })
                                .when(row.is_cursor && has_preview_child && is_panel_focused, |this| {
                                    this.child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(theme.ink_muted)
                                            .child("›"),
                                    )
                                })
                                .child(
                                    div()
                                        .max_w(px(120.0))
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(theme.ink_muted)
                                        .child(row.meta.clone()),
                                ),
                        ),
                )
                .when(!row.subtitle.is_empty() || row.badge.is_some(), |this| {
                    this.child(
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
                            .when_some(row.badge.clone(), |r, (label, tone)| {
                                let (bg, fg) = if tone == Tone::Alert {
                                    (theme.alert_soft, theme.alert)
                                } else {
                                    (theme.inset_bg, theme.ink_muted)
                                };
                                r.child(
                                    div()
                                        .flex_none()
                                        .px(px(5.5))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(bg)
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(label),
                                )
                            }),
                    )
                }),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_tabular_row<F>(
    panel_id: PanelId,
    bid: &str,
    row: &ProjectedRow,
    is_panel_focused: bool,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(ListWidgetEvent, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let row_key = row.key.clone();
    let row_bg = if row.is_marked {
        theme.marked_bg
    } else if row.is_cursor && is_panel_focused {
        theme.cursor_bg
    } else if row.is_cursor {
        theme.inset_bg
    } else {
        gpui::transparent_black()
    };
    let row_border = if row.is_marked && row.is_cursor && is_panel_focused {
        theme.ink.opacity(0.30)
    } else {
        gpui::transparent_black()
    };

    div()
        .id(SharedString::from(format!("{}-tr-{}", bid, row.key)))
        .flex()
        .flex_row()
        .items_center()
        .py(px(7.5))
        .pr(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(row_border)
        .bg(row_bg)
        .when(interactive, |d| {
            d.when(allow_hover && !row.is_cursor && !row.is_marked, |d| {
                d.hover(|s| s.bg(theme.hover_bg))
            })
            .cursor_pointer()
            .on_click(move |ev, window, cx| {
                let (shift, cmd) = match ev {
                    gpui::ClickEvent::Mouse(m) => {
                        (m.down.modifiers.shift, m.down.modifiers.platform)
                    }
                    gpui::ClickEvent::Keyboard(_) => (false, false),
                };
                on_event(
                    ListWidgetEvent::ClickRow {
                        panel_id,
                        row_key: row_key.clone(),
                        shift_range: shift,
                        cmd_toggle: cmd,
                        open_focused: ev.click_count() >= 2,
                    },
                    window,
                    cx,
                );
            })
        })
        .child(
            div()
                .w(px(3.0))
                .h(px(16.0))
                .ml(px(4.0))
                .mr(px(8.0))
                .rounded_full()
                .flex_none()
                .bg(if row.is_marked {
                    theme.ink
                } else {
                    gpui::transparent_black()
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .children(row.cells.iter().enumerate().map(|(c_idx, cell)| {
                    div()
                        .when(c_idx == 2, |c| c.flex_grow().flex_basis(px(120.0)).min_w_0())
                        .when(c_idx != 2, |c| c.flex_1().min_w_0())
                        .truncate()
                        .font_family(if c_idx == 0 { FONT_MONO } else { FONT_SANS })
                        .text_size(px(12.0))
                        .text_color(if c_idx == 0 {
                            theme.ink
                        } else {
                            theme.ink_secondary
                        })
                        .child(cell.clone())
                })),
        )
        .into_any_element()
}
