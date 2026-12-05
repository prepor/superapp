//! The single reusable GPUI ListView brick renderer.
//!
//! - True monochrome design (no checkbox column clutter!)
//! - Multi-selection marks show as a crisp 3px solid ink bar inside left padding
//! - Unifies standard lists, checkable task lists, and multi-column SQL tables
//! - Inline `/` filter bar with `@` autocomplete and non-blocking diagnostics
//! - Dedicated "MARKED · HIDDEN BY FILTER" band

use std::rc::Rc;

use gpui::{
    AnyElement, FontWeight, ListSizingBehavior, MouseButton, SharedString, UniformListScrollHandle,
    Window, div, prelude::*, px, uniform_list,
};
use superapp_core::{
    Brick, ListViewModel, PanelId, PanelView, ProjectedRow, Tone, sanitize_single_line,
};

use crate::text_input::{EditableText, SharedCursor};
use crate::theme::{FONT_MONO, FONT_SANS, Theme};

#[derive(Clone, Debug)]
pub enum ListWidgetEvent {
    FocusFilter {
        panel_id: PanelId,
        list_id: String,
        generation: u64,
    },
    FocusFilterAtCaret {
        panel_id: PanelId,
        list_id: String,
        generation: u64,
    },
    ClearFilter {
        panel_id: PanelId,
        list_id: String,
        generation: u64,
    },
    InsertTag {
        panel_id: PanelId,
        list_id: String,
        generation: u64,
        tag: String,
    },
    AcceptAutocomplete {
        panel_id: PanelId,
        list_id: String,
        generation: u64,
        index: usize,
    },
    ClickRow {
        panel_id: PanelId,
        list_id: String,
        generation: u64,
        row_key: String,
        shift_range: bool,
        cmd_toggle: bool,
        open_focused: bool,
    },
    ToggleMark {
        panel_id: PanelId,
        list_id: String,
        generation: u64,
        row_key: String,
    },
    ClearMarks {
        panel_id: PanelId,
        list_id: String,
        generation: u64,
    },
}

/// Returns `true` when a panel combines `Brick::ListView` with rich custom layout bricks
/// (`Brick::Custom`) or multiple `Brick::ListView`s, so the outer panel body must stay vertically
/// scrollable while each `ListView` keeps a bounded virtualized viewport height.
pub fn panel_has_composite_list(view: &PanelView) -> bool {
    let mut list_count = 0usize;
    let mut has_custom = false;
    for b in &view.document.bricks {
        match b {
            Brick::ListView(_) => list_count += 1,
            Brick::Custom(_) | Brick::PanelApprovals(_) => has_custom = true,
            _ => {}
        }
    }
    list_count > 1 || (list_count == 1 && has_custom)
}

#[allow(clippy::too_many_arguments)]
pub fn render_list_view<F>(
    panel_id: PanelId,
    view: &Rc<PanelView>,
    brick_idx: usize,
    vm: &ListViewModel,
    is_panel_focused: bool,
    has_preview_child: bool,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    filter_cursor: &SharedCursor,
    list_scroll: Option<&UniformListScrollHandle>,
    on_event: F,
) -> AnyElement
where
    F: Fn(ListWidgetEvent, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let bid = format!("lv-p{}-{}", panel_id.0, vm.id);
    let list_id = vm.id.clone();
    let generation = view.custom_panel_generation;
    let focus_cb = on_event.clone();
    let focus_list_id = list_id.clone();
    let focus_caret_cb = on_event.clone();
    let focus_caret_list_id = list_id.clone();
    let clear_cb = on_event.clone();
    let clear_list_id = list_id.clone();
    let clear_marks_cb = on_event.clone();
    let clear_marks_list_id = list_id.clone();
    let is_tabular = !vm.columns.is_empty();
    let is_filter_active = vm.filter_focused && is_panel_focused;
    let uniform_two_line = !is_tabular
        && vm
            .rows
            .iter()
            .any(|r| !r.subtitle.is_empty() || r.badge.is_some());
    let has_section_headers = !is_tabular && vm.rows.iter().any(|r| r.section_header.is_some());

    let is_composite_list = panel_has_composite_list(view);
    let mut root = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(8.0));
    if interactive && list_scroll.is_some() {
        if is_composite_list {
            root = root.flex_shrink_0().overflow_hidden();
        } else {
            root = root.flex_1().min_h_0().overflow_hidden();
        }
    }

    root
        // 1. Minimal Monochrome Filter Bar
        .child(
            div()
                .flex_none()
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
                        } else if is_filter_active {
                            theme.border_focused
                        } else {
                            theme.border_subtle
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("{}-filter-input", bid)))
                                .h_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .min_w_0()
                                .flex_1()
                                .when(interactive, |d| {
                                    d.cursor_text().on_mouse_down(
                                        MouseButton::Left,
                                        move |_, window, cx| {
                                            cx.stop_propagation();
                                            focus_cb(
                                                ListWidgetEvent::FocusFilter {
                                                    panel_id,
                                                    list_id: focus_list_id.clone(),
                                                    generation,
                                                },
                                                window,
                                                cx,
                                            );
                                        },
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .font_family(FONT_MONO)
                                        .text_color(if is_filter_active {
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
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_size(px(12.5))
                                        .font_family(if vm.filter_text.contains('@') {
                                            FONT_MONO
                                        } else {
                                            FONT_SANS
                                        })
                                        .text_color(if interactive || !vm.filter_text.is_empty() {
                                            theme.ink
                                        } else {
                                            theme.ink_muted
                                        })
                                        .child(if interactive {
                                            EditableText::new(
                                                format!("{}-filter-txt", bid),
                                                vm.filter_text.clone(),
                                                Some(SharedString::from(vm.placeholder.clone())),
                                                filter_cursor.clone(),
                                                is_filter_active,
                                                theme.text_selection_bg,
                                                theme.ink,
                                                theme.ink_muted,
                                            )
                                            .on_focus(move |window, cx| {
                                                focus_caret_cb(
                                                    ListWidgetEvent::FocusFilterAtCaret {
                                                        panel_id,
                                                        list_id: focus_caret_list_id.clone(),
                                                        generation,
                                                    },
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .into_any_element()
                                        } else if vm.filter_text.is_empty() {
                                            vm.placeholder.clone().into_any_element()
                                        } else {
                                            vm.filter_text.clone().into_any_element()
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
                                            .flex_none()
                                            .whitespace_nowrap()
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
                                                        ListWidgetEvent::ClearMarks {
                                                            panel_id,
                                                            list_id: clear_marks_list_id.clone(),
                                                            generation,
                                                        },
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
                                        .flex_none()
                                        .whitespace_nowrap()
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
                                                    ListWidgetEvent::ClearFilter {
                                                        panel_id,
                                                        list_id: clear_list_id.clone(),
                                                        generation,
                                                    },
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .child("×"),
                                    )
                                }),
                        ),
                )
                // Tag chips (visible when filter is focused or active, hidden while `@` autocomplete
                // is open, and capped to 8 chips so 20+ column SQL tables never crowd the list!)
                .when(
                    interactive
                        && !vm.available_tags.is_empty()
                        && vm.autocomplete.is_empty()
                        && ((vm.filter_focused && is_panel_focused) || !vm.filter_text.is_empty()),
                    |this| {
                        const MAX_QUICK_TAGS: usize = 8;
                        let overflow = vm.available_tags.len().saturating_sub(MAX_QUICK_TAGS);
                        this.child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.0))
                                .children(
                                    vm.available_tags
                                        .iter()
                                        .take(MAX_QUICK_TAGS)
                                        .enumerate()
                                        .map(|(ti, tag)| {
                                            let cb = on_event.clone();
                                            let tag_clone = tag.clone();
                                            let tag_list_id = list_id.clone();
                                            div()
                                                .id(SharedString::from(format!(
                                                    "{}-qt-{}",
                                                    bid, ti
                                                )))
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded(px(5.0))
                                                .bg(theme.inset_bg)
                                                .font_family(FONT_MONO)
                                                .text_size(px(10.0))
                                                .text_color(theme.ink_secondary)
                                                .cursor_pointer()
                                                .hover(|s| {
                                                    s.bg(theme.cursor_bg).text_color(theme.ink)
                                                })
                                                .on_click(move |_, window, cx| {
                                                    cb(
                                                        ListWidgetEvent::InsertTag {
                                                            panel_id,
                                                            list_id: tag_list_id.clone(),
                                                            generation,
                                                            tag: tag_clone.clone(),
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                })
                                                .child(tag.clone())
                                        }),
                                )
                                .when(overflow > 0, |d| {
                                    d.child(
                                        div()
                                            .px(px(4.0))
                                            .font_family(FONT_MONO)
                                            .text_size(px(10.0))
                                            .text_color(theme.ink_muted)
                                            .child(format!("+{overflow} via @")),
                                    )
                                }),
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
                                let ac_list_id = list_id.clone();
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
                                                list_id: ac_list_id.clone(),
                                                generation,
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
                                            .child(sanitize_single_line(&item.display)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(11.0))
                                            .text_color(theme.ink_muted)
                                            .truncate()
                                            .child(sanitize_single_line(&item.detail)),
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
        // 2. Hidden Marked Rows Band (pure monochrome, bounded height so viewport is never crushed)
        .when(!vm.hidden_marked.is_empty(), |this| {
            const MAX_HIDDEN_MARKED_VISIBLE: usize = 3;
            let hidden_overflow = vm
                .hidden_marked
                .len()
                .saturating_sub(MAX_HIDDEN_MARKED_VISIBLE);
            this.child(
                div()
                    .flex_none()
                    .max_h(px(110.0))
                    .overflow_hidden()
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
                    .children(
                        vm.hidden_marked
                            .iter()
                            .take(MAX_HIDDEN_MARKED_VISIBLE)
                            .enumerate()
                            .map(|(hi, row)| {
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
                                            .child(sanitize_single_line(&row.title)),
                                    )
                                    .when(interactive, |d| {
                                        let tm_list_id = list_id.clone();
                                        d.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "{}-hmu-{}",
                                                    bid, hi
                                                )))
                                                .text_size(px(10.5))
                                                .text_color(theme.ink_muted)
                                                .cursor_pointer()
                                                .hover(|s| s.text_color(theme.ink))
                                                .on_click(move |_, window, cx| {
                                                    cb(
                                                        ListWidgetEvent::ToggleMark {
                                                            panel_id,
                                                            list_id: tm_list_id.clone(),
                                                            generation,
                                                            row_key: rk.clone(),
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                })
                                                .child("×"),
                                        )
                                    })
                            }),
                    )
                    .when(hidden_overflow > 0, |d| {
                        d.child(
                            div()
                                .text_size(px(10.5))
                                .font_family(FONT_MONO)
                                .text_color(theme.ink_muted)
                                .child(format!("+{hidden_overflow} more hidden")),
                        )
                    }),
            )
        })
        // 3. Optional Tabular Column Header (when used as a SQL/Data Table)
        .when(is_tabular, |this| {
            this.child(
                div()
                    .flex_none()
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
                    .gap(px(10.0))
                    .children(vm.columns.iter().enumerate().map(|(c_idx, col)| {
                        let weight = vm
                            .column_weights
                            .get(c_idx)
                            .map(|&w| (w.max(30) as f32) / 100.0)
                            .unwrap_or(1.0);
                        let mut cell = div()
                            .min_w_0()
                            .truncate()
                            .font_family(FONT_MONO)
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_muted)
                            .child(sanitize_single_line(&col.to_uppercase()));
                        cell.style().flex_grow = Some(weight);
                        cell.style().flex_shrink = Some(1.0);
                        cell.style().flex_basis = Some(px(0.0).into());
                        cell
                    })),
            )
        })
        // 4. Rows (NO checkboxes — 3px solid monochrome left mark rail!)
        // Virtualized `uniform_list` in interactive mode -> O(visible) 120 FPS even at 50,000+ rows!
        .child(if vm.rows.is_empty() {
            div()
                .when(!is_composite_list, |d| d.flex_1())
                .w_full()
                .py(px(22.0))
                .text_size(px(12.5))
                .text_color(theme.ink_muted)
                .text_center()
                .child("No matching items")
                .into_any_element()
        } else if interactive && let Some(scroll_handle) = list_scroll {
            let view_rc = Rc::clone(view);
            let bid_c = bid.clone();
            let list_id_c = list_id.clone();
            let theme_c = *theme;
            let on_event_c = on_event.clone();
            let row_count = vm.rows.len();
            let ul = uniform_list(
                SharedString::from(format!("{}-rows", bid)),
                row_count,
                move |range, _window, _cx| {
                    let Some(Brick::ListView(vm)) = view_rc.document.bricks.get(brick_idx) else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|ix| vm.rows.get(ix).map(|row| (ix, row)))
                        .map(|(ix, row)| {
                            let inner = if is_tabular {
                                render_tabular_row(
                                    panel_id,
                                    &list_id_c,
                                    generation,
                                    &bid_c,
                                    &vm.column_weights,
                                    row,
                                    is_panel_focused,
                                    true,
                                    allow_hover,
                                    &theme_c,
                                    on_event_c.clone(),
                                )
                            } else {
                                render_standard_row(
                                    panel_id,
                                    &list_id_c,
                                    generation,
                                    &bid_c,
                                    row,
                                    is_panel_focused,
                                    has_preview_child,
                                    true,
                                    allow_hover,
                                    uniform_two_line,
                                    &theme_c,
                                    on_event_c.clone(),
                                )
                            };
                            // Fixed 2px bottom spacing inside uniform slot for exact item height.
                            // When date section headers are present (e.g. Calendar Agenda), reserve a
                            // uniform 18px eyebrow band above every row so `uniform_list` stays O(visible) 120 FPS!
                            let slot = if has_section_headers {
                                let hdr_el = if let Some(ref hdr) = row.section_header {
                                    div()
                                        .w_full()
                                        .h(px(18.0))
                                        .px(px(6.0))
                                        .border_b_1()
                                        .border_color(theme_c.border_subtle)
                                        .flex()
                                        .items_center()
                                        .font_family(FONT_MONO)
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme_c.ink_secondary)
                                        .child(sanitize_single_line(&hdr.to_uppercase()))
                                } else {
                                    div().w_full().h(px(18.0))
                                };
                                div()
                                    .w_full()
                                    .pb(px(2.0))
                                    .flex()
                                    .flex_col()
                                    .child(hdr_el)
                                    .child(inner)
                                    .into_any_element()
                            } else {
                                div().w_full().pb(px(2.0)).child(inner).into_any_element()
                            };
                            #[cfg(feature = "test-harness")]
                            let slot = {
                                let row_key = row.key.clone();
                                let row_is_cursor = row.is_cursor;
                                crate::test_probe::probe_layout(
                                    slot,
                                    move |bounds, clip_bounds, _window, cx| {
                                        if let Some(probe) = cx
                                            .try_global::<crate::test_probe::DesktopTestProbe>()
                                        {
                                            probe.record_list_row(
                                                panel_id,
                                                ix,
                                                row_key,
                                                row_is_cursor,
                                                bounds,
                                                clip_bounds,
                                            );
                                        }
                                    },
                                )
                            };
                            #[cfg(not(feature = "test-harness"))]
                            let _ = ix;
                            slot
                        })
                        .collect()
                },
            );
            let mut ul = if is_composite_list {
                let est_row_h = if is_tabular {
                    34.0
                } else if uniform_two_line {
                    58.0
                } else {
                    38.0
                };
                let bounded_h = ((row_count.min(10) as f32) * est_row_h + 12.0).clamp(160.0, 440.0);
                ul.flex_shrink_0().w_full().h(px(bounded_h))
            } else {
                ul.flex_1().w_full().min_h_0()
            }
            .with_sizing_behavior(ListSizingBehavior::Auto)
            .track_scroll(scroll_handle.clone());
            ul.style().restrict_scroll_to_axis = Some(true);
            let ul_el = ul.into_any_element();
            #[cfg(feature = "test-harness")]
            let ul_el = crate::test_probe::probe_layout(
                ul_el,
                move |bounds, clip_bounds, _window, cx| {
                    if let Some(probe) = cx.try_global::<crate::test_probe::DesktopTestProbe>() {
                        probe.record_list_viewport(panel_id, bounds, clip_bounds);
                    }
                },
            );
            ul_el
        } else {
            // Miniature non-interactive path (Overview zoom / Ctrl+Tab preview): cap rows for 120 FPS!
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(vm.rows.iter().take(18).map(|row| {
                    if is_tabular {
                        render_tabular_row(
                            panel_id,
                            &list_id,
                            generation,
                            &bid,
                            &vm.column_weights,
                            row,
                            is_panel_focused,
                            false,
                            false,
                            theme,
                            on_event.clone(),
                        )
                    } else {
                        render_standard_row(
                            panel_id,
                            &list_id,
                            generation,
                            &bid,
                            row,
                            is_panel_focused,
                            has_preview_child,
                            false,
                            false,
                            uniform_two_line,
                            theme,
                            on_event.clone(),
                        )
                    }
                }))
                .into_any_element()
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_standard_row<F>(
    panel_id: PanelId,
    list_id: &str,
    generation: u64,
    bid: &str,
    row: &ProjectedRow,
    is_panel_focused: bool,
    has_preview_child: bool,
    interactive: bool,
    allow_hover: bool,
    uniform_two_line: bool,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(ListWidgetEvent, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let row_key = row.key.clone();
    let list_id_owned = list_id.to_string();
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
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .h(px(if uniform_two_line { 58.0 } else { 40.0 }))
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
                        list_id: list_id_owned.clone(),
                        generation,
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
        .child({
            let content = div()
                .flex_1()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .pr(px(8.0))
                .py(px(6.0))
                .flex()
                .flex_col()
                .gap(px(2.5))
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
                                        .child(sanitize_single_line(&row.title)),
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
                                        .child(sanitize_single_line(&row.meta)),
                                ),
                        ),
                )
                .when(!row.subtitle.is_empty() || row.badge.is_some(), |this| {
                    this.child(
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
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(theme.ink_secondary)
                                    .child(sanitize_single_line(&row.subtitle)),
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
                                        .child(sanitize_single_line(&label)),
                                )
                            }),
                    )
                })
                .into_any_element();
            #[cfg(feature = "test-harness")]
            let content = {
                let rk = row.key.clone();
                crate::test_probe::probe_layout(content, move |bounds, _clip, _window, cx| {
                    if let Some(probe) = cx.try_global::<crate::test_probe::DesktopTestProbe>() {
                        probe.record_list_row_content(panel_id, rk.clone(), bounds);
                    }
                })
            };
            content
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_tabular_row<F>(
    panel_id: PanelId,
    list_id: &str,
    generation: u64,
    bid: &str,
    column_weights: &[u16],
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
    let list_id_owned = list_id.to_string();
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
        .h(px(34.0))
        .flex()
        .flex_row()
        .items_center()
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
                        list_id: list_id_owned.clone(),
                        generation,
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
                .gap(px(10.0))
                .children(row.cells.iter().enumerate().map(|(c_idx, cell)| {
                    let weight = column_weights
                        .get(c_idx)
                        .map(|&w| (w.max(30) as f32) / 100.0)
                        .unwrap_or(1.0);
                    let is_null = row
                        .cell_nulls
                        .get(c_idx)
                        .copied()
                        .unwrap_or_else(|| cell == "NULL");
                    let mut el = div()
                        .min_w_0()
                        .truncate()
                        .font_family(if c_idx == 0 || is_null {
                            FONT_MONO
                        } else {
                            FONT_SANS
                        })
                        .text_size(px(if is_null { 11.0 } else { 12.0 }))
                        .text_color(if is_null {
                            theme.ink_muted
                        } else if c_idx == 0 {
                            theme.ink
                        } else {
                            theme.ink_secondary
                        })
                        .child(sanitize_single_line(cell));
                    el.style().flex_grow = Some(weight);
                    el.style().flex_shrink = Some(1.0);
                    el.style().flex_basis = Some(px(0.0).into());
                    el
                })),
        )
        .into_any_element()
}
