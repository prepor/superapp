//! The single reusable GPUI ListView brick renderer with continuous spatial scaling.
//!
//! Renders cleanly at both 1:1 live scale (`scale = 1.0`) and continuously scaled
//! down during Overview zoom-out (`scale ~ 0.45`) so zoomed-out panels are THE
//! EXACT SAME live panels without view-swapping.

use gpui::{AnyElement, FontWeight, SharedString, Window, div, prelude::*, px};
use superapp_core::{ListViewModel, PanelId, ProjectedRow};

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
    scale: f32,
    interactive: bool,
    zoom_max_rows: Option<usize>,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(ListWidgetEvent, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let s = scale.clamp(0.35, 1.0);
    let fast_zoom = zoom_max_rows.is_some();
    let bid = format!("lv-p{}-{}", panel_id.0, vm.id);
    let focus_cb = on_event.clone();
    let clear_cb = on_event.clone();
    let clear_marks_cb = on_event.clone();
    let is_tabular = !vm.columns.is_empty();
    let visible_rows = match zoom_max_rows {
        Some(limit) => &vm.rows[..vm.rows.len().min(limit)],
        None => &vm.rows[..],
    };

    div()
        .flex()
        .flex_col()
        .gap(px(8.0 * s))
        // 1. Minimal Monochrome Filter Bar
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.0 * s))
                .child(
                    div()
                        .id(SharedString::from(format!("{}-filter", bid)))
                        .h(px(32.0 * s))
                        .px(px(10.0 * s))
                        .rounded(px(8.0 * s))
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
                        .gap(px(8.0 * s))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0 * s))
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .text_size(px(11.0 * s))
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
                                        .when(!fast_zoom, |d| d.truncate())
                                        .when(fast_zoom, |d| d.whitespace_nowrap().overflow_hidden())
                                        .text_size(px(12.5 * s))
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
                                .gap(px(6.0 * s))
                                .flex_none()
                                .when(vm.marked_count > 0, |this| {
                                    this.child(
                                        div()
                                            .id(SharedString::from(format!("{}-mk-cnt", bid)))
                                            .px(px(6.0 * s))
                                            .py(px(1.0 * s))
                                            .rounded(px(4.0 * s))
                                            .bg(theme.ink)
                                            .text_size(px(10.0 * s))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.ink_inverse)
                                            .when(interactive, |d| {
                                                d.cursor_pointer().on_click(move |_, window, cx| {
                                                    clear_marks_cb(
                                                        ListWidgetEvent::ClearMarks { panel_id },
                                                        window,
                                                        cx,
                                                    );
                                                })
                                            })
                                            .child(format!("{} marked ×", vm.marked_count)),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(10.5 * s))
                                        .font_family(FONT_MONO)
                                        .text_color(theme.ink_muted)
                                        .child(format!("{}/{}", vm.matched_count, vm.total_count)),
                                )
                                .when(!vm.filter_text.is_empty() && interactive, |this| {
                                    this.child(
                                        div()
                                            .id(SharedString::from(format!("{}-flt-clr", bid)))
                                            .px(px(4.0 * s))
                                            .text_size(px(11.0 * s))
                                            .text_color(theme.ink_secondary)
                                            .cursor_pointer()
                                            .hover(|st| st.text_color(theme.ink))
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
                .when(
                    interactive
                        && !vm.available_tags.is_empty()
                        && (vm.filter_focused || !vm.filter_text.is_empty()),
                    |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.0 * s))
                                .children(vm.available_tags.iter().enumerate().map(|(ti, tag)| {
                                    let cb = on_event.clone();
                                    let tag_clone = tag.clone();
                                    div()
                                        .id(SharedString::from(format!("{}-qt-{}", bid, ti)))
                                        .px(px(6.0 * s))
                                        .py(px(1.5 * s))
                                        .rounded(px(5.0 * s))
                                        .bg(theme.inset_bg)
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.0 * s))
                                        .text_color(theme.ink_secondary)
                                        .cursor_pointer()
                                        .hover(|st| st.bg(theme.cursor_bg).text_color(theme.ink))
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
                .when(interactive && !vm.autocomplete.is_empty() && vm.filter_focused, |this| {
                    this.child(
                        div()
                            .rounded(px(8.0 * s))
                            .bg(theme.panel_focused_bg)
                            .border_1()
                            .border_color(theme.border_focused)
                            .p(px(4.0 * s))
                            .flex()
                            .flex_col()
                            .gap(px(2.0 * s))
                            .children(vm.autocomplete.iter().enumerate().map(|(ai, item)| {
                                let is_sel = ai == vm.autocomplete_selected;
                                let cb = on_event.clone();
                                div()
                                    .id(SharedString::from(format!("{}-ac-{}", bid, ai)))
                                    .px(px(8.0 * s))
                                    .py(px(5.0 * s))
                                    .rounded(px(5.0 * s))
                                    .bg(if is_sel {
                                        theme.cursor_bg
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .cursor_pointer()
                                    .hover(|st| st.bg(theme.hover_bg))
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
                                    .gap(px(8.0 * s))
                                    .child(
                                        div()
                                            .font_family(FONT_MONO)
                                            .text_size(px(11.5 * s))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.ink)
                                            .child(item.display.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0 * s))
                                            .text_color(theme.ink_muted)
                                            .truncate()
                                            .child(item.detail.clone()),
                                    )
                            })),
                    )
                })
                .when(!vm.filter_errors.is_empty(), |this| {
                    this.child(
                        div()
                            .px(px(8.0 * s))
                            .py(px(4.0 * s))
                            .rounded(px(6.0 * s))
                            .bg(theme.alert_soft)
                            .text_size(px(11.0 * s))
                            .text_color(theme.alert)
                            .child(vm.filter_errors.join(" · ")),
                    )
                }),
        )
        // 2. Hidden Marked Rows Band
        .when(!vm.hidden_marked.is_empty(), |this| {
            this.child(
                div()
                    .p(px(9.0 * s))
                    .rounded(px(8.0 * s))
                    .bg(theme.inset_bg)
                    .border_l_2()
                    .border_color(theme.ink)
                    .flex()
                    .flex_col()
                    .gap(px(4.0 * s))
                    .child(
                        div()
                            .text_size(px(9.5 * s))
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
                            .gap(px(8.0 * s))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.0 * s))
                                    .text_color(theme.ink)
                                    .child(row.title.clone()),
                            )
                            .when(interactive, |d| {
                                d.child(
                                    div()
                                        .id(SharedString::from(format!("{}-hmu-{}", bid, hi)))
                                        .text_size(px(10.5 * s))
                                        .text_color(theme.ink_muted)
                                        .cursor_pointer()
                                        .hover(|st| st.text_color(theme.ink))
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
        // 3. Optional Tabular Column Header
        .when(is_tabular, |this| {
            this.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .px(px(12.0 * s))
                    .py(px(6.0 * s))
                    .border_b_1()
                    .border_color(theme.border)
                    .gap(px(10.0 * s))
                    .children(vm.columns.iter().enumerate().map(|(c_idx, col)| {
                        div()
                            .when(c_idx == 2, |c| c.flex_1().min_w_0())
                            .when(c_idx != 2, |c| c.w(px(96.0 * s)).flex_none())
                            .text_size(px(9.5 * s))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_muted)
                            .child(col.to_uppercase())
                    })),
            )
        })
        // 4. Rows
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0 * s))
                .children(visible_rows.iter().enumerate().map(|(r_idx, row)| {
                    if is_tabular {
                        render_tabular_row(
                            panel_id,
                            &bid,
                            r_idx,
                            row,
                            is_panel_focused,
                            s,
                            interactive,
                            fast_zoom,
                            theme,
                            on_event.clone(),
                        )
                    } else {
                        render_standard_row(
                            panel_id,
                            &bid,
                            r_idx,
                            row,
                            is_panel_focused,
                            has_preview_child,
                            s,
                            interactive,
                            fast_zoom,
                            theme,
                            on_event.clone(),
                        )
                    }
                }))
                .when(vm.rows.is_empty(), |this| {
                    this.child(
                        div()
                            .py(px(22.0 * s))
                            .text_size(px(12.5 * s))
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
    row_idx: usize,
    row: &ProjectedRow,
    is_panel_focused: bool,
    has_preview_child: bool,
    s: f32,
    interactive: bool,
    fast_zoom: bool,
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

    div()
        .id(SharedString::from(format!("{}-r-{}", bid, row_idx)))
        .flex()
        .flex_row()
        .items_center()
        .rounded(px(8.0 * s))
        .bg(row_bg)
        .when(interactive, |d| {
            d.hover(|st| st.bg(theme.hover_bg))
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
        // Monochrome 3px left mark rail (zero checkboxes!)
        .child(
            div()
                .w(px((3.0 * s).max(2.0)))
                .h(px(28.0 * s))
                .ml(px(4.0 * s))
                .mr(px(8.0 * s))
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
                .pr(px(10.0 * s))
                .py(px(8.5 * s))
                .flex()
                .flex_col()
                .gap(px(2.5 * s))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0 * s))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0 * s))
                                .min_w_0()
                                .flex_1()
                                .when_some(row.checked, |this, done| {
                                    this.child(
                                        div()
                                            .flex_none()
                                            .font_family(FONT_MONO)
                                            .text_size(px(11.0 * s))
                                            .text_color(if done {
                                                theme.ink
                                            } else {
                                                theme.ink_muted
                                            })
                                            .child(if done { "✓" } else { "○" }),
                                    )
                                })
                                .when(row.unread, |this| {
                                    this.child(
                                        div()
                                            .w(px((5.5 * s).max(3.5)))
                                            .h(px((5.5 * s).max(3.5)))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(theme.signal),
                                    )
                                })
                                .when(row.starred, |this| {
                                    this.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(10.5 * s))
                                            .text_color(theme.ink)
                                            .child("★"),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .when(!fast_zoom, |d| d.truncate())
                                        .when(fast_zoom, |d| d.whitespace_nowrap().overflow_hidden())
                                        .text_size(px(13.5 * s))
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
                                .gap(px(6.0 * s))
                                .flex_none()
                                .when(row.is_retained, |this| {
                                    this.child(
                                        div()
                                            .text_size(px(9.5 * s))
                                            .text_color(theme.ink_muted)
                                            .child("retained"),
                                    )
                                })
                                .when(row.is_cursor && has_preview_child && is_panel_focused, |this| {
                                    this.child(
                                        div()
                                            .text_size(px(10.0 * s))
                                            .text_color(theme.ink_muted)
                                            .child("›"),
                                    )
                                })
                                .child(
                                    div()
                                        .whitespace_nowrap()
                                        .text_size(px(11.0 * s))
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
                            .gap(px(8.0 * s))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .when(!fast_zoom, |d| d.truncate())
                                    .when(fast_zoom, |d| d.whitespace_nowrap().overflow_hidden())
                                    .text_size(px(12.0 * s))
                                    .text_color(theme.ink_secondary)
                                    .child(row.subtitle.clone()),
                            )
                            .when_some(row.badge.clone(), |r, (label, _tone)| {
                                r.child(
                                    div()
                                        .flex_none()
                                        .px(px(5.5 * s))
                                        .py(px(1.0 * s))
                                        .rounded(px(4.0 * s))
                                        .bg(theme.inset_bg)
                                        .text_size(px(9.5 * s))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.ink_muted)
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
    row_idx: usize,
    row: &ProjectedRow,
    is_panel_focused: bool,
    s: f32,
    interactive: bool,
    fast_zoom: bool,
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
    } else {
        gpui::transparent_black()
    };

    div()
        .id(SharedString::from(format!("{}-tr-{}", bid, row_idx)))
        .flex()
        .flex_row()
        .items_center()
        .py(px(7.5 * s))
        .pr(px(10.0 * s))
        .rounded(px(6.0 * s))
        .bg(row_bg)
        .when(interactive, |d| {
            d.hover(|st| st.bg(theme.hover_bg))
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
                .w(px((3.0 * s).max(2.0)))
                .h(px(16.0 * s))
                .ml(px(4.0 * s))
                .mr(px(8.0 * s))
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
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0 * s))
                .children(row.cells.iter().enumerate().map(|(c_idx, cell)| {
                    div()
                        .when(c_idx == 2, |c| c.flex_1().min_w_0())
                        .when(c_idx != 2, |c| c.w(px(96.0 * s)).flex_none())
                        .when(!fast_zoom, |d| d.truncate())
                        .when(fast_zoom, |d| d.whitespace_nowrap().overflow_hidden())
                        .font_family(if c_idx == 0 { FONT_MONO } else { FONT_SANS })
                        .text_size(px(12.0 * s))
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
