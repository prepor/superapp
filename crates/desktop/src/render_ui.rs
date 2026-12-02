//! Renderer for the 6 minimal, composable bricks of Superapp v2 with continuous
//! spatial zoom scaling (`scale: 1.0 -> ~0.45`) so zooming out into Overview
//! smoothly scales THE EXACT SAME live panels!

use gpui::{AnyElement, FontWeight, SharedString, div, prelude::*, px, relative};
use superapp_core::{Brick, NavTarget, PanelId, TextKind, Tone, UiDocument};

use crate::list_widget::{ListWidgetEvent, render_list_view};
use crate::selectable::{SelectableText, SharedSelection};
use crate::theme::{FONT_MONO, Theme};

#[derive(Clone, Debug)]
pub enum BlockEvent {
    List(ListWidgetEvent),
    OpenLink {
        panel_id: PanelId,
        target: NavTarget,
    },
    FocusEditor {
        panel_id: PanelId,
    },
}

fn clamp_preview_text(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_document<F>(
    panel_id: PanelId,
    doc: &UiDocument,
    is_focused: bool,
    has_preview_child: bool,
    editing_panel: Option<PanelId>,
    scale: f32,
    interactive: bool,
    zoom_height_hint: Option<f32>,
    theme: &Theme,
    selection: &SharedSelection,
    on_event: F,
) -> Vec<AnyElement>
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let s = scale.clamp(0.35, 1.0);
    // While zoomed out in Overview, avoid shaping/rasterizing invisible bricks
    // that fall completely below the clipped card height (pixel-identical inside bounds).
    let max_bricks = if zoom_height_hint.is_some() {
        doc.bricks.len().min(4)
    } else {
        doc.bricks.len()
    };

    doc.bricks[..max_bricks]
        .iter()
        .enumerate()
        .map(|(brick_idx, brick)| {
            render_brick(
                panel_id,
                brick_idx,
                brick,
                is_focused,
                has_preview_child,
                editing_panel == Some(panel_id),
                s,
                interactive,
                zoom_height_hint,
                theme,
                selection,
                on_event.clone(),
            )
        })
        .collect()
}

fn text_node(
    id: String,
    text: String,
    interactive: bool,
    selection: &SharedSelection,
    theme: &Theme,
) -> AnyElement {
    if interactive {
        SelectableText::new(id, text, selection.clone(), theme.text_selection_bg).into_any_element()
    } else {
        text.into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn render_brick<F>(
    panel_id: PanelId,
    brick_idx: usize,
    brick: &Brick,
    is_focused: bool,
    has_preview_child: bool,
    is_editing_active: bool,
    s: f32,
    interactive: bool,
    zoom_height_hint: Option<f32>,
    theme: &Theme,
    selection: &SharedSelection,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let bid = format!("p{}-b{}", panel_id.0, brick_idx);
    let fast_zoom = zoom_height_hint.is_some();

    match brick {
        Brick::Header {
            eyebrow,
            title,
            stats,
        } => {
            let mut col = div().flex().flex_col().gap(px(3.0 * s)).mb(px(4.0 * s));
            if let Some(eyebrow) = eyebrow {
                col = col.child(
                    div()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_size(px(10.0 * s))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_focused {
                            theme.ink_secondary
                        } else {
                            theme.ink_muted
                        })
                        .child(eyebrow.clone()),
                );
            }
            col = col.child(
                div()
                    .when(fast_zoom, |d| d.whitespace_nowrap().overflow_hidden())
                    .text_size(px(30.0 * s))
                    .line_height(relative(1.1))
                    .font_weight(FontWeight::LIGHT)
                    .text_color(theme.ink)
                    .child(text_node(
                        format!("{}-h", bid),
                        title.clone(),
                        interactive,
                        selection,
                        theme,
                    )),
            );
            if !stats.is_empty() {
                col = col.child(
                    div()
                        .mt(px(4.0 * s))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(14.0 * s))
                        .children(stats.iter().map(|st| {
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0 * s))
                                .when(st.tone == Tone::Signal, |d| {
                                    d.child(
                                        div()
                                            .w(px((5.5 * s).max(3.5)))
                                            .h(px((5.5 * s).max(3.5)))
                                            .rounded_full()
                                            .bg(theme.signal),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(12.5 * s))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.ink)
                                        .child(st.value.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0 * s))
                                        .text_color(theme.ink_muted)
                                        .child(st.label.clone()),
                                )
                        })),
                );
            }
            col.into_any_element()
        }

        Brick::ListView(vm) => {
            let on_event = on_event.clone();
            let max_rows = zoom_height_hint.map(|h| {
                let row_h = (42.0 * s).max(16.0);
                (((h - 60.0 * s).max(row_h) / row_h).ceil() as usize + 1).clamp(3, 10)
            });
            render_list_view(
                panel_id,
                vm,
                is_focused,
                has_preview_child,
                s,
                interactive,
                max_rows,
                theme,
                move |lv_ev, window, cx| on_event(BlockEvent::List(lv_ev), window, cx),
            )
        }

        Brick::Meta(entries) => div()
            .flex()
            .flex_col()
            .gap(px(6.0 * s))
            .p(px(12.0 * s))
            .rounded(px(8.0 * s))
            .bg(theme.inset_bg)
            .children(entries.iter().enumerate().map(|(i, entry)| {
                let mut row = div()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .gap(px(12.0 * s))
                    .child(
                        div()
                            .w(px(68.0 * s))
                            .flex_none()
                            .text_size(px(10.0 * s))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_muted)
                            .child(entry.key.clone()),
                    );

                if let Some(target) = &entry.link {
                    let target = target.clone();
                    let on_event = on_event.clone();
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("{}-ml-{}", bid, i)))
                            .flex_1()
                            .text_size(px(13.0 * s))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.ink)
                            .underline()
                            .when(interactive, |d| {
                                d.cursor_pointer().hover(|st| st.opacity(0.7)).on_click(
                                    move |_, window, cx| {
                                        on_event(
                                            BlockEvent::OpenLink {
                                                panel_id,
                                                target: target.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    },
                                )
                            })
                            .child(format!("{} ↗", entry.value)),
                    );
                } else {
                    row = row.child(
                        div()
                            .flex_1()
                            .text_size(px(13.0 * s))
                            .text_color(theme.ink)
                            .child(text_node(
                                format!("{}-mv-{}", bid, i),
                                entry.value.clone(),
                                interactive,
                                selection,
                                theme,
                            )),
                    );
                }
                row
            }))
            .into_any_element(),

        Brick::Text(runs) => {
            let visible_runs = if fast_zoom {
                &runs[..runs.len().min(3)]
            } else {
                &runs[..]
            };
            div()
                .flex()
                .flex_col()
                .gap(px(10.0 * s))
                .children(visible_runs.iter().enumerate().map(|(i, run)| {
                    let tid = format!("{}-t-{}", bid, i);
                    let content = if fast_zoom {
                        clamp_preview_text(&run.content, 240)
                    } else {
                        run.content.clone()
                    };
                    match &run.kind {
                        TextKind::Subheading => div()
                            .when(fast_zoom, |d| d.whitespace_nowrap().overflow_hidden())
                            .text_size(px(14.5 * s))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink)
                            .child(text_node(tid, content, interactive, selection, theme))
                            .into_any_element(),
                        TextKind::Quote => div()
                            .pl(px(12.0 * s))
                            .border_l_2()
                            .border_color(theme.border_preview)
                            .text_size(px(13.5 * s))
                            .line_height(relative(1.55))
                            .text_color(theme.ink_secondary)
                            .child(text_node(tid, content, interactive, selection, theme))
                            .into_any_element(),
                        TextKind::Code { language, caption } => div()
                            .rounded(px(8.0 * s))
                            .bg(theme.inset_bg)
                            .border_1()
                            .border_color(theme.border_subtle)
                            .overflow_hidden()
                            .child(
                                div()
                                    .px(px(11.0 * s))
                                    .py(px(5.0 * s))
                                    .border_b_1()
                                    .border_color(theme.border_subtle)
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .text_size(px(9.5 * s))
                                    .font_family(FONT_MONO)
                                    .text_color(theme.ink_muted)
                                    .child(caption.clone().unwrap_or_else(|| language.clone()))
                                    .child(language.clone()),
                            )
                            .child(
                                div()
                                    .p(px(11.0 * s))
                                    .font_family(FONT_MONO)
                                    .text_size(px(12.0 * s))
                                    .line_height(relative(1.5))
                                    .text_color(theme.ink)
                                    .child(text_node(tid, content, interactive, selection, theme)),
                            )
                            .into_any_element(),
                        TextKind::Callout(tone) => div()
                            .p(px(11.0 * s))
                            .rounded(px(8.0 * s))
                            .bg(theme.tone_soft_bg(*tone))
                            .border_l_2()
                            .border_color(theme.tone_fg(*tone))
                            .text_size(px(13.0 * s))
                            .line_height(relative(1.5))
                            .text_color(theme.ink)
                            .child(text_node(tid, content, interactive, selection, theme))
                            .into_any_element(),
                        TextKind::Body => div()
                            .text_size(px(14.0 * s))
                            .line_height(relative(1.6))
                            .text_color(theme.ink_secondary)
                            .child(text_node(tid, content, interactive, selection, theme))
                            .into_any_element(),
                    }
                }))
                .into_any_element()
        }

        Brick::Feed(entries) => {
            let visible_entries = if fast_zoom {
                &entries[..entries.len().min(2)]
            } else {
                &entries[..]
            };
            div()
                .flex()
                .flex_col()
                .gap(px(10.0 * s))
                .children(visible_entries.iter().enumerate().map(|(i, e)| {
                    let body = if fast_zoom {
                        clamp_preview_text(&e.body, 220)
                    } else {
                        e.body.clone()
                    };
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0 * s))
                        .p(px(13.0 * s))
                        .rounded(px(9.0 * s))
                        .bg(if e.emphasized {
                            theme.cursor_bg
                        } else {
                            theme.inset_bg
                        })
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_baseline()
                                .justify_between()
                                .gap(px(8.0 * s))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_baseline()
                                        .gap(px(7.0 * s))
                                        .child(
                                            div()
                                                .whitespace_nowrap()
                                                .text_size(px(12.5 * s))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.ink)
                                                .child(e.author.clone()),
                                        )
                                        .when_some(e.role.clone(), |d, role| {
                                            d.child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_size(px(11.0 * s))
                                                    .text_color(theme.ink_muted)
                                                    .child(role),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .whitespace_nowrap()
                                        .text_size(px(10.5 * s))
                                        .text_color(theme.ink_muted)
                                        .child(e.timestamp.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(13.5 * s))
                                .line_height(relative(1.58))
                                .text_color(theme.ink)
                                .child(text_node(
                                    format!("{}-fd-{}", bid, i),
                                    body,
                                    interactive,
                                    selection,
                                    theme,
                                )),
                        )
                }))
                .into_any_element()
        }

        Brick::Editor {
            label,
            content,
            placeholder,
            status,
            ..
        } => {
            let on_event = on_event.clone();
            let display_text = if content.is_empty() {
                placeholder.clone()
            } else if fast_zoom {
                clamp_preview_text(content, 300)
            } else if is_editing_active && interactive {
                format!("{}▏", content)
            } else {
                content.clone()
            };

            div()
                .id(SharedString::from(format!("{}-ed", bid)))
                .flex()
                .flex_col()
                .rounded(px(9.0 * s))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(if is_editing_active && interactive {
                    theme.border_focused
                } else {
                    theme.border_subtle
                })
                .when(interactive, |d| {
                    d.cursor_text().on_click(move |_, window, cx| {
                        on_event(BlockEvent::FocusEditor { panel_id }, window, cx);
                    })
                })
                .child(
                    div()
                        .px(px(13.0 * s))
                        .py(px(7.0 * s))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(10.0 * s))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_editing_active {
                                    theme.ink
                                } else {
                                    theme.ink_muted
                                })
                                .child(if is_editing_active && interactive {
                                    format!("{} · TYPING", label)
                                } else {
                                    label.clone()
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(10.5 * s))
                                .font_family(FONT_MONO)
                                .text_color(theme.ink_muted)
                                .child(status.clone()),
                        ),
                )
                .child(
                    div()
                        .p(px(14.0 * s))
                        .min_h(px(220.0 * s))
                        .text_size(px(14.0 * s))
                        .line_height(relative(1.62))
                        .text_color(if content.is_empty() {
                            theme.ink_muted
                        } else {
                            theme.ink
                        })
                        .child(text_node(
                            format!("{}-ed-txt", bid),
                            display_text,
                            interactive,
                            selection,
                            theme,
                        )),
                )
                .into_any_element()
        }
    }
}
