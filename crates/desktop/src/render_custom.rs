//! Native GPUI renderer for Tier-2 curated monochrome custom panel primitives
//! (`Brick::Custom(CustomUiNode)`).
//!
//! Strictly enforces the Superapp v2 visual system (`DESIGN.md`):
//! - True monochrome light palette only; Vermilion (`theme.alert`) strictly for errors/destructive
//!   states, Signal Blue (`theme.signal`) strictly for tiny attention dots
//! - `.min_w_0()` on all flex/row variable-text children so narrow 4u panels never overflow
//! - `SelectableText` on prose by default when `interactive == true`; lightweight plain elements
//!   during non-interactive Overview miniatures to preserve the <= 2.0ms Overview frame budget.

use gpui::{AnyElement, FontWeight, MouseButton, SharedString, div, prelude::*, px, relative};
use superapp_core::{
    CustomAlign, CustomFontWeight, CustomInk, CustomJustify, CustomNodeKind, CustomStyle,
    CustomSurface, CustomUiNode, PanelId, Tone,
};

use crate::render_ui::BlockEvent;
use crate::selectable::{SelectableText, SharedSelection};
use crate::text_input::{EditableText, SharedCursor};
use crate::theme::{FONT_MONO, Theme};

const MAX_OVERVIEW_DEPTH: usize = 16;
const MAX_INTERACTIVE_DEPTH: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParentLayout {
    Column,
    Row,
    Wrap,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowSlot {
    Default,
    AbsorbFlex,
    KeepIntrinsic,
}

#[allow(clippy::too_many_arguments)]
pub fn render_custom_node<F>(
    panel_id: PanelId,
    generation: u64,
    node_path: &str,
    node: &CustomUiNode,
    active_form_field: Option<&(PanelId, String)>,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    form_cursor: &SharedCursor,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    render_node_inner(
        panel_id,
        generation,
        node_path,
        node,
        0,
        ParentLayout::Column,
        RowSlot::Default,
        false,
        active_form_field,
        interactive,
        allow_hover,
        theme,
        selection,
        form_cursor,
        on_event,
    )
}

fn json_string_escaped(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn map_weight(w: CustomFontWeight) -> FontWeight {
    match w {
        CustomFontWeight::Light => FontWeight::LIGHT,
        CustomFontWeight::Regular => FontWeight::NORMAL,
        CustomFontWeight::Medium => FontWeight::MEDIUM,
        CustomFontWeight::Semibold => FontWeight::SEMIBOLD,
    }
}

fn resolve_ink(style: &CustomStyle, theme: &Theme) -> gpui::Hsla {
    match style.tone {
        Tone::Alert => return theme.alert,
        Tone::Signal => return theme.signal,
        Tone::Strong => return theme.ink,
        Tone::Neutral => {}
    }
    match style.ink {
        CustomInk::Default => theme.ink,
        CustomInk::Secondary => theme.ink_secondary,
        CustomInk::Muted => theme.ink_muted,
        CustomInk::Inverse => theme.ink_inverse,
    }
}

fn node_defaults_flex_in_row(node: &CustomUiNode) -> bool {
    matches!(
        node.kind,
        CustomNodeKind::Column
            | CustomNodeKind::Wrap
            | CustomNodeKind::Card { .. }
            | CustomNodeKind::Scroll { .. }
            | CustomNodeKind::Metric { .. }
            | CustomNodeKind::Progress { .. }
            | CustomNodeKind::BarChart { .. }
            | CustomNodeKind::Sparkline { .. }
            | CustomNodeKind::Input { .. }
    )
}

fn node_is_flex_in_row(node: &CustomUiNode) -> bool {
    node.style.flex_weight.is_some_and(|w| w > 0)
        || node.style.fill_width
        || node_defaults_flex_in_row(node)
}

fn apply_flex_weight(mut el: gpui::Div, weight: u8) -> gpui::Div {
    let s = el.style();
    s.flex_grow = Some(weight as f32);
    s.flex_shrink = Some(1.0);
    s.flex_basis = Some(px(0.0).into());
    el.min_w_0()
}

fn apply_layout_sizing(
    mut el: gpui::Div,
    parent: ParentLayout,
    row_slot: RowSlot,
    default_fill_in_col: bool,
    default_flex_in_row: bool,
    style: &CustomStyle,
) -> gpui::Div {
    match parent {
        ParentLayout::Row => {
            if let Some(weight) = style.flex_weight
                && weight > 0
            {
                el = apply_flex_weight(el, weight);
            } else if row_slot == RowSlot::AbsorbFlex {
                el = apply_flex_weight(el, 1);
            } else if row_slot == RowSlot::KeepIntrinsic {
                el = el.flex_none();
            } else if style.fill_width || default_flex_in_row {
                el = apply_flex_weight(el, 1);
            } else {
                el = el.min_w_0().flex_shrink();
            }
        }
        ParentLayout::Column => {
            // Never allow vertical siblings inside a Column to be flex-shrunk into overlapping
            // the next sibling when content exceeds the scrollable panel viewport height.
            el = el.flex_shrink_0().min_w_0();
            if style.fill_width || default_fill_in_col {
                el = el.w_full();
            } else {
                el = el.max_w_full();
            }
        }
        ParentLayout::Wrap => {
            el = el.min_w_0();
            if style.fill_width {
                el = el.w_full();
            } else {
                el = el.max_w_full();
            }
        }
    }
    el
}

fn is_short_row_trailing_node(node: &CustomUiNode) -> bool {
    if node.style.flex_weight.is_some() || node.style.fill_width {
        return false;
    }
    match &node.kind {
        CustomNodeKind::Badge { .. } | CustomNodeKind::Button { .. } => true,
        CustomNodeKind::Text { text, .. } => {
            text.chars().count() <= 24 && !text.contains('\n') && !text.contains('\r')
        }
        _ => false,
    }
}

fn apply_common_style(mut el: gpui::Div, style: &CustomStyle, theme: &Theme) -> gpui::Div {
    el = el.min_w_0();
    match style.surface {
        CustomSurface::Transparent => {}
        CustomSurface::Surface => el = el.bg(theme.panel_focused_bg),
        CustomSurface::Inset => el = el.bg(theme.inset_bg),
        CustomSurface::Cursor => el = el.bg(theme.cursor_bg),
    }
    if style.border {
        el = el.border_1().border_color(if style.tone == Tone::Alert {
            theme.alert
        } else {
            theme.border
        });
    }
    if style.radius_px > 0 {
        el = el.rounded(px(style.radius_px as f32));
    }
    if style.pad_x_px > 0 {
        el = el.px(px(style.pad_x_px as f32));
    }
    if style.pad_y_px > 0 {
        el = el.py(px(style.pad_y_px as f32));
    }
    if style.gap_px > 0 {
        el = el.gap(px(style.gap_px as f32));
    }
    el = match style.align {
        CustomAlign::Start => el.items_start(),
        CustomAlign::Center => el.items_center(),
        CustomAlign::End => el.items_end(),
        CustomAlign::Stretch => el,
    };
    el = match style.justify {
        CustomJustify::Start => el.justify_start(),
        CustomJustify::Center => el.justify_center(),
        CustomJustify::End => el.justify_end(),
        CustomJustify::SpaceBetween => el.justify_between(),
    };
    el
}

fn render_text_content(
    id: String,
    text: String,
    selectable: bool,
    interactive: bool,
    selection: &SharedSelection,
    theme: &Theme,
) -> AnyElement {
    if interactive && selectable {
        SelectableText::new(id, text, selection.clone(), theme.text_selection_bg).into_any_element()
    } else {
        text.into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn render_children<F>(
    panel_id: PanelId,
    generation: u64,
    parent_path: &str,
    children: &[CustomUiNode],
    depth: usize,
    parent_layout: ParentLayout,
    space_between_pair: bool,
    inside_clickable: bool,
    active_form_field: Option<&(PanelId, String)>,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    form_cursor: &SharedCursor,
    on_event: &F,
) -> Vec<AnyElement>
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let absorb_leading_text = space_between_pair
        && parent_layout == ParentLayout::Row
        && children.len() == 2
        && matches!(children[0].kind, CustomNodeKind::Text { .. })
        && is_short_row_trailing_node(&children[1]);
    let has_flex_sibling = parent_layout == ParentLayout::Row
        && (absorb_leading_text || children.iter().any(node_is_flex_in_row));

    children
        .iter()
        .enumerate()
        .map(|(idx, child)| {
            let child_path = format!("{parent_path}-{idx}");
            let slot = if absorb_leading_text {
                if idx == 0 {
                    RowSlot::AbsorbFlex
                } else {
                    RowSlot::KeepIntrinsic
                }
            } else if has_flex_sibling && is_short_row_trailing_node(child) {
                RowSlot::KeepIntrinsic
            } else {
                RowSlot::Default
            };
            render_node_inner(
                panel_id,
                generation,
                &child_path,
                child,
                depth + 1,
                parent_layout,
                slot,
                inside_clickable,
                active_form_field,
                interactive,
                allow_hover,
                theme,
                selection,
                form_cursor,
                on_event.clone(),
            )
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn render_node_inner<F>(
    panel_id: PanelId,
    generation: u64,
    node_path: &str,
    node: &CustomUiNode,
    depth: usize,
    parent_layout: ParentLayout,
    row_slot: RowSlot,
    inside_clickable: bool,
    active_form_field: Option<&(PanelId, String)>,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    form_cursor: &SharedCursor,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let max_depth = if interactive {
        MAX_INTERACTIVE_DEPTH
    } else {
        MAX_OVERVIEW_DEPTH
    };
    if depth >= max_depth {
        return div().into_any_element();
    }

    let style = &node.style;

    match &node.kind {
        CustomNodeKind::Column => {
            let kids = render_children(
                panel_id,
                generation,
                node_path,
                &node.children,
                depth,
                ParentLayout::Column,
                false,
                inside_clickable,
                active_form_field,
                interactive,
                allow_hover,
                theme,
                selection,
                form_cursor,
                &on_event,
            );
            let el = apply_layout_sizing(
                div().flex().flex_col(),
                parent_layout,
                row_slot,
                true,
                true,
                style,
            );
            apply_common_style(el, style, theme)
                .children(kids)
                .into_any_element()
        }
        CustomNodeKind::Row => {
            let kids = render_children(
                panel_id,
                generation,
                node_path,
                &node.children,
                depth,
                ParentLayout::Row,
                style.justify == CustomJustify::SpaceBetween,
                inside_clickable,
                active_form_field,
                interactive,
                allow_hover,
                theme,
                selection,
                form_cursor,
                &on_event,
            );
            let el = apply_layout_sizing(
                div().flex().flex_row(),
                parent_layout,
                row_slot,
                true,
                false,
                style,
            );
            apply_common_style(el, style, theme)
                .children(kids)
                .into_any_element()
        }
        CustomNodeKind::Wrap => {
            let kids = render_children(
                panel_id,
                generation,
                node_path,
                &node.children,
                depth,
                ParentLayout::Wrap,
                false,
                inside_clickable,
                active_form_field,
                interactive,
                allow_hover,
                theme,
                selection,
                form_cursor,
                &on_event,
            );
            let el = apply_layout_sizing(
                div().flex().flex_row().flex_wrap(),
                parent_layout,
                row_slot,
                true,
                true,
                style,
            );
            apply_common_style(el, style, theme)
                .children(kids)
                .into_any_element()
        }
        CustomNodeKind::Card { on_click } => {
            let is_clickable = interactive && on_click.is_some();
            let kids = render_children(
                panel_id,
                generation,
                node_path,
                &node.children,
                depth,
                ParentLayout::Column,
                false,
                inside_clickable || is_clickable,
                active_form_field,
                interactive,
                allow_hover,
                theme,
                selection,
                form_cursor,
                &on_event,
            );
            let mut card = apply_layout_sizing(
                div()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .bg(match style.surface {
                        CustomSurface::Transparent => theme.inset_bg,
                        CustomSurface::Surface => theme.panel_focused_bg,
                        CustomSurface::Inset => theme.inset_bg,
                        CustomSurface::Cursor => theme.cursor_bg,
                    })
                    .border_1()
                    .border_color(if style.tone == Tone::Alert {
                        theme.alert
                    } else if style.surface == CustomSurface::Cursor {
                        theme.border_focused
                    } else {
                        theme.border_subtle
                    })
                    .rounded(px(if style.radius_px > 0 {
                        style.radius_px as f32
                    } else {
                        4.0
                    }))
                    .px(px(if style.pad_x_px > 0 {
                        style.pad_x_px as f32
                    } else {
                        12.0
                    }))
                    .py(px(if style.pad_y_px > 0 {
                        style.pad_y_px as f32
                    } else {
                        10.0
                    }))
                    .gap(px(if style.gap_px > 0 {
                        style.gap_px as f32
                    } else {
                        6.0
                    })),
                parent_layout,
                row_slot,
                true,
                true,
                style,
            );
            card = match style.align {
                CustomAlign::Start => card.items_start(),
                CustomAlign::Center => card.items_center(),
                CustomAlign::End => card.items_end(),
                CustomAlign::Stretch => card,
            };
            card = match style.justify {
                CustomJustify::Start => card.justify_start(),
                CustomJustify::Center => card.justify_center(),
                CustomJustify::End => card.justify_end(),
                CustomJustify::SpaceBetween => card.justify_between(),
            };
            if let Some(cb_id) = *on_click
                && interactive
            {
                let cb = on_event.clone();
                let hover_bg = theme.hover_bg;
                card = card
                    .cursor_pointer()
                    .when(allow_hover && style.surface != CustomSurface::Cursor, |d| {
                        d.hover(move |s| s.bg(hover_bg))
                    })
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        cb(
                            BlockEvent::CustomPanelCallback {
                                panel_id,
                                generation,
                                callback_id: cb_id,
                                payload_json: "{}".into(),
                            },
                            window,
                            cx,
                        );
                    });
            }
            card.children(kids).into_any_element()
        }
        CustomNodeKind::Scroll { max_height_px } => {
            let kids = render_children(
                panel_id,
                generation,
                node_path,
                &node.children,
                depth,
                ParentLayout::Column,
                false,
                inside_clickable,
                active_form_field,
                interactive,
                allow_hover,
                theme,
                selection,
                form_cursor,
                &on_event,
            );
            let el = apply_layout_sizing(
                div().flex().flex_col(),
                parent_layout,
                row_slot,
                true,
                true,
                style,
            );
            let mut el = apply_common_style(el, style, theme);
            if let Some(mh) = max_height_px {
                el = el.max_h(px(*mh as f32));
                if interactive {
                    return el
                        .id(SharedString::from(format!("{node_path}-scroll")))
                        .overflow_y_scroll()
                        .children(kids)
                        .into_any_element();
                } else {
                    el = el.overflow_hidden();
                }
            }
            el.children(kids).into_any_element()
        }
        CustomNodeKind::Divider => div()
            .flex_shrink_0()
            .w_full()
            .h(px(1.0))
            .bg(theme.border_subtle)
            .my(px(4.0))
            .into_any_element(),
        CustomNodeKind::Spacer { size_px } => div()
            .flex_none()
            .w(px(*size_px as f32))
            .h(px(*size_px as f32))
            .into_any_element(),
        CustomNodeKind::Text { text, selectable } => {
            let keep_single_line = row_slot == RowSlot::KeepIntrinsic;
            let base = apply_layout_sizing(
                div().overflow_hidden(),
                parent_layout,
                row_slot,
                true,
                false,
                style,
            );
            let mut el = apply_common_style(base, style, theme)
                .text_size(px(style.font_size.px()))
                .line_height(relative(1.45))
                .font_weight(map_weight(style.font_weight))
                .text_color(resolve_ink(style, theme));
            if style.mono {
                el = el.font_family(FONT_MONO);
            }
            if style.truncate {
                el = el.truncate();
            } else if keep_single_line {
                // Keep non-flex row counters/labels (e.g. "423 / 508") on one intrinsic line so
                // Taffy never squishes SelectableText into a 1-char-wide vertical stack.
                el = el.whitespace_nowrap();
            }
            el.child(render_text_content(
                format!("{node_path}-t"),
                text.clone(),
                *selectable && !inside_clickable && !style.truncate && !keep_single_line,
                interactive,
                selection,
                theme,
            ))
            .into_any_element()
        }
        CustomNodeKind::Metric {
            label,
            value,
            detail,
            tone,
        } => {
            let val_color = match tone {
                Tone::Alert => theme.alert,
                _ => theme.ink,
            };
            let base = apply_layout_sizing(
                div()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .px(px(if style.pad_x_px > 0 {
                        style.pad_x_px as f32
                    } else {
                        10.0
                    }))
                    .py(px(if style.pad_y_px > 0 {
                        style.pad_y_px as f32
                    } else {
                        8.0
                    }))
                    .bg(match style.surface {
                        CustomSurface::Transparent => theme.inset_bg,
                        CustomSurface::Surface => theme.panel_focused_bg,
                        CustomSurface::Inset => theme.inset_bg,
                        CustomSurface::Cursor => theme.cursor_bg,
                    })
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(theme.border_subtle),
                parent_layout,
                row_slot,
                true,
                true,
                style,
            );
            let mut box_el = apply_common_style(base, style, theme);
            box_el = box_el
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .when(matches!(tone, Tone::Signal | Tone::Alert), |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .w(px(5.5))
                                    .h(px(5.5))
                                    .rounded_full()
                                    .bg(if *tone == Tone::Alert {
                                        theme.alert
                                    } else {
                                        theme.signal
                                    }),
                            )
                        })
                        .child(
                            div()
                                .flex_auto()
                                .min_w_0()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.ink_muted)
                                .truncate()
                                .child(label.clone()),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .text_size(px(22.0))
                        .line_height(relative(1.15))
                        .font_weight(FontWeight::LIGHT)
                        .text_color(val_color)
                        .child(render_text_content(
                            format!("{node_path}-mv"),
                            value.clone(),
                            !inside_clickable,
                            interactive,
                            selection,
                            theme,
                        )),
                );
            if let Some(det) = detail
                && !det.trim().is_empty()
            {
                box_el = box_el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .text_size(px(11.5))
                        .text_color(theme.ink_secondary)
                        .child(render_text_content(
                            format!("{node_path}-md"),
                            det.clone(),
                            !inside_clickable,
                            interactive,
                            selection,
                            theme,
                        )),
                );
            }
            box_el.into_any_element()
        }
        CustomNodeKind::Badge { label, tone } => {
            let (bg, fg, border_c, dot_color) = match tone {
                Tone::Alert => (theme.alert_soft, theme.alert, theme.alert_soft, Some(theme.alert)),
                Tone::Strong => (theme.ink, theme.ink_inverse, theme.ink, None),
                Tone::Signal => (theme.inset_bg, theme.ink, theme.border_subtle, Some(theme.signal)),
                Tone::Neutral => (theme.inset_bg, theme.ink_secondary, theme.border_subtle, None),
            };
            div()
                .flex_none()
                .when(parent_layout != ParentLayout::Row, |d| d.max_w_full())
                .min_w_0()
                .overflow_hidden()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .px(px(7.0))
                .py(px(1.5))
                .rounded_full()
                .bg(bg)
                .border_1()
                .border_color(border_c)
                .when_some(dot_color, |d, dot_bg| {
                    d.child(
                        div()
                            .flex_none()
                            .w(px(5.0))
                            .h(px(5.0))
                            .rounded_full()
                            .bg(dot_bg),
                    )
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(label.clone()),
                )
                .into_any_element()
        }
        CustomNodeKind::Progress {
            value_permille,
            label,
            tone,
        } => {
            let frac = (*value_permille).min(1000) as f32 / 1000.0;
            let fill_color = match tone {
                Tone::Alert => theme.alert,
                Tone::Signal => theme.signal,
                _ => theme.ink,
            };
            let pct_text = format!("{}%", (frac * 100.0).round() as u32);
            let base = apply_layout_sizing(
                div().flex().flex_col().gap(px(4.0)),
                parent_layout,
                row_slot,
                true,
                true,
                style,
            );
            let mut col = apply_common_style(base, style, theme);
            if let Some(lbl) = label {
                col = col.child(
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
                                .text_size(px(12.0))
                                .text_color(theme.ink_secondary)
                                .truncate()
                                .child(lbl.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.5))
                                .font_family(FONT_MONO)
                                .text_color(theme.ink_muted)
                                .child(pct_text),
                        ),
                );
            }
            col = col.child(
                div()
                    .w_full()
                    .h(px(5.0))
                    .rounded(px(2.5))
                    .bg(theme.border_subtle)
                    .overflow_hidden()
                    .child(div().h_full().w(relative(frac)).bg(fill_color)),
            );
            col.into_any_element()
        }
        CustomNodeKind::BarChart { items, max_value } => {
            let max_v = max_value
                .filter(|&m| m > 0)
                .unwrap_or_else(|| {
                    items
                        .iter()
                        .map(|i| i.value.max(0))
                        .max()
                        .unwrap_or(1)
                        .max(1)
                });
            let base = apply_layout_sizing(
                div().flex().flex_col().gap(px(7.0)),
                parent_layout,
                row_slot,
                true,
                true,
                style,
            );
            apply_common_style(base, style, theme)
                .children(items.iter().map(|item| {
                    let frac = (item.value.max(0) as f32 / max_v as f32).clamp(0.0, 1.0);
                    let bar_color = match item.tone {
                        Tone::Alert => theme.alert,
                        Tone::Signal => theme.signal,
                        Tone::Strong => theme.ink,
                        Tone::Neutral => theme.ink_secondary,
                    };
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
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
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.0))
                                        .text_color(theme.ink)
                                        .truncate()
                                        .child(item.label.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.5))
                                        .font_family(FONT_MONO)
                                        .text_color(theme.ink_muted)
                                        .child(
                                            item.detail
                                                .clone()
                                                .unwrap_or_else(|| item.value.to_string()),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(6.0))
                                .rounded(px(2.0))
                                .bg(theme.inset_bg)
                                .overflow_hidden()
                                .child(div().h_full().w(relative(frac)).bg(bar_color)),
                        )
                }))
                .into_any_element()
        }
        CustomNodeKind::Sparkline {
            values,
            label,
            tone,
        } => {
            let min_v = values.iter().copied().min().unwrap_or(0) as f64;
            let max_v = values.iter().copied().max().unwrap_or(1) as f64;
            let span = (max_v - min_v).max(1.0);
            let bar_color = match tone {
                Tone::Alert => theme.alert,
                Tone::Signal => theme.signal,
                _ => theme.ink,
            };
            let base = apply_layout_sizing(
                div().flex().flex_col().gap(px(4.0)),
                parent_layout,
                row_slot,
                true,
                true,
                style,
            );
            let mut col = apply_common_style(base, style, theme);
            if let Some(lbl) = label {
                col = col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(theme.ink_muted)
                        .child(lbl.clone()),
                );
            }
            col = col.child(
                div()
                    .w_full()
                    .h(px(30.0))
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(2.0))
                    .children(values.iter().map(|&v| {
                        let frac = (((v as f64) - min_v) / span).clamp(0.08, 1.0) as f32;
                        div()
                            .flex_1()
                            .h(px((frac * 28.0).max(2.0)))
                            .rounded(px(1.0))
                            .bg(bar_color)
                    })),
            );
            col.into_any_element()
        }
        CustomNodeKind::Spinner { label } => apply_layout_sizing(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .py(px(2.0)),
            parent_layout,
            row_slot,
            true,
            false,
            style,
        )
        .child(
            div()
                .flex_none()
                .w(px(6.0))
                .h(px(6.0))
                .rounded_full()
                .bg(theme.ink_muted),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_size(px(12.5))
                .text_color(theme.ink_secondary)
                .child(label.clone().unwrap_or_else(|| "Loading…".into())),
        )
        .into_any_element(),
        CustomNodeKind::Button {
            label,
            tone,
            disabled,
            on_click,
        } => {
            let (bg, fg, border_c, hover_bg) = if *disabled {
                (theme.inset_bg, theme.ink_muted, theme.border_subtle, theme.inset_bg)
            } else {
                match tone {
                    Tone::Strong => (theme.ink, theme.ink_inverse, theme.ink, theme.ink_secondary),
                    Tone::Alert => (theme.alert_soft, theme.alert, theme.alert, theme.alert_soft),
                    _ => (
                        theme.panel_focused_bg,
                        theme.ink,
                        theme.border,
                        theme.hover_bg,
                    ),
                }
            };
            let mut btn = div()
                .flex_none()
                .when(parent_layout != ParentLayout::Row, |d| d.max_w_full())
                .min_w_0()
                .overflow_hidden()
                .px(px(11.0))
                .py(px(5.0))
                .rounded(px(4.0))
                .bg(bg)
                .border_1()
                .border_color(border_c)
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child(div().min_w_0().truncate().child(label.clone()));
            if interactive && !*disabled {
                let cb = on_event.clone();
                let cb_id = *on_click;
                btn = btn
                    .cursor_pointer()
                    .when(allow_hover, |d| d.hover(move |s| s.bg(hover_bg)))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        cb(
                            BlockEvent::CustomPanelCallback {
                                panel_id,
                                generation,
                                callback_id: cb_id,
                                payload_json: "{}".into(),
                            },
                            window,
                            cx,
                        );
                    });
            }
            btn.into_any_element()
        }
        CustomNodeKind::Toggle {
            label,
            checked,
            disabled,
            on_change,
        } => {
            let next_checked = !*checked;
            let mut row = apply_layout_sizing(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .py(px(3.0)),
                parent_layout,
                row_slot,
                true,
                false,
                style,
            )
            .child(
                div()
                    .flex_none()
                    .w(px(28.0))
                    .h(px(16.0))
                    .rounded(px(8.0))
                    .px(px(2.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .when(*checked, |d| d.justify_end().bg(theme.ink))
                    .when(!*checked, |d| {
                        d.justify_start()
                            .bg(theme.border)
                            .border_1()
                            .border_color(theme.border_preview)
                    })
                    .child(
                        div()
                            .w(px(12.0))
                            .h(px(12.0))
                            .rounded_full()
                            .bg(theme.panel_focused_bg),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_size(px(13.0))
                    .text_color(if *disabled {
                        theme.ink_muted
                    } else {
                        theme.ink
                    })
                    .child(label.clone()),
            );
            if interactive && !*disabled {
                let cb = on_event.clone();
                let cb_id = *on_change;
                row = row
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        cb(
                            BlockEvent::CustomPanelCallback {
                                panel_id,
                                generation,
                                callback_id: cb_id,
                                payload_json: format!(r#"{{"checked":{next_checked}}}"#),
                            },
                            window,
                            cx,
                        );
                    });
            }
            row.into_any_element()
        }
        CustomNodeKind::Tabs {
            items,
            active_id,
            on_select,
        } => {
            let cb_id = *on_select;
            div()
                .flex_shrink_0()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(4.0))
                .border_b_1()
                .border_color(theme.border_subtle)
                .pb(px(6.0))
                .children(items.iter().map(|item| {
                    let is_active = item.id == *active_id;
                    let item_id = item.id.clone();
                    let cb = on_event.clone();
                    let hover_bg = theme.hover_bg;
                    let mut tab = div()
                        .flex_none()
                        .max_w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(4.0))
                        .text_size(px(12.0))
                        .font_weight(if is_active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .bg(if is_active {
                            theme.cursor_bg
                        } else {
                            gpui::transparent_black()
                        })
                        .text_color(if is_active {
                            theme.ink
                        } else {
                            theme.ink_secondary
                        })
                        .child(div().min_w_0().truncate().child(item.label.clone()));
                    if interactive {
                        tab = tab
                            .cursor_pointer()
                            .when(allow_hover && !is_active, |d| {
                                d.hover(move |s| s.bg(hover_bg))
                            })
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                cx.stop_propagation();
                                let payload = format!(r#"{{"id":{}}}"#, json_string_escaped(&item_id));
                                cb(
                                    BlockEvent::CustomPanelCallback {
                                        panel_id,
                                        generation,
                                        callback_id: cb_id,
                                        payload_json: payload,
                                    },
                                    window,
                                    cx,
                                );
                            });
                    }
                    tab
                }))
                .into_any_element()
        }
        CustomNodeKind::Input {
            input_id,
            value,
            placeholder,
            multiline,
            ..
        } => {
            let is_active_field = interactive
                && active_form_field
                    .is_some_and(|(pid, fid)| *pid == panel_id && fid == input_id);
            let field_click = input_id.clone();
            let field_caret = input_id.clone();
            let on_click_cb = on_event.clone();
            let on_caret_cb = on_event;
            let mut box_el = apply_layout_sizing(
                div()
                    .overflow_hidden()
                    .px(px(10.0))
                    .py(px(7.0))
                    .when(*multiline, |d| d.min_h(px(72.0)))
                    .rounded(px(4.0))
                    .bg(theme.panel_focused_bg)
                    .border_1()
                    .border_color(if is_active_field {
                        theme.border_focused
                    } else {
                        theme.border
                    })
                    .text_size(px(13.0))
                    .line_height(relative(1.45))
                    .text_color(theme.ink),
                parent_layout,
                row_slot,
                true,
                true,
                style,
            );
            if interactive {
                box_el = box_el
                    .cursor_text()
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        on_click_cb(
                            BlockEvent::FocusFormField {
                                panel_id,
                                field_id: field_click.clone(),
                                custom_generation: generation,
                            },
                            window,
                            cx,
                        );
                    })
                    .child(
                        EditableText::new(
                            format!("{node_path}-in"),
                            value.clone(),
                            Some(SharedString::from(placeholder.clone())),
                            form_cursor.clone(),
                            is_active_field,
                            theme.text_selection_bg,
                            theme.ink,
                            theme.ink_muted,
                        )
                        .on_focus(move |window, cx| {
                            on_caret_cb(
                                BlockEvent::FocusFormFieldAtCaret {
                                    panel_id,
                                    field_id: field_caret.clone(),
                                    custom_generation: generation,
                                },
                                window,
                                cx,
                            );
                        }),
                    );
            } else {
                box_el = box_el
                    .text_color(if value.is_empty() {
                        theme.ink_muted
                    } else {
                        theme.ink
                    })
                    .child(if value.is_empty() {
                        placeholder.clone()
                    } else {
                        value.clone()
                    });
            }
            box_el.into_any_element()
        }
    }
}
