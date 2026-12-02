//! Renderer for the 6 minimal, composable bricks of Superapp v2.
//!
//! Bricks: `Header`, `ListView`, `Meta`, `Text`, `Feed`, `Editor`.
//! True monochrome palette + default multi-line text selection everywhere.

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

#[allow(clippy::too_many_arguments)]
pub fn render_document<F>(
    panel_id: PanelId,
    doc: &UiDocument,
    is_focused: bool,
    has_preview_child: bool,
    editing_panel: Option<PanelId>,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    on_event: F,
) -> Vec<AnyElement>
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    doc.bricks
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
                interactive,
                allow_hover,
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
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let bid = format!("p{}-b{}", panel_id.0, brick_idx);

    match brick {
        // 1. Header: Windows Phone display typography + optional inline minimal stats
        Brick::Header {
            eyebrow,
            title,
            stats,
        } => {
            let mut col = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .mb(px(4.0));
            if let Some(eyebrow) = eyebrow {
                col = col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(px(10.0))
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
                    .w_full()
                    .min_w_0()
                    .text_size(px(30.0))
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
                        .mt(px(4.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(14.0))
                        .children(stats.iter().map(|s| {
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .when(s.tone == Tone::Signal, |d| {
                                    d.child(
                                        div()
                                            .w(px(5.5))
                                            .h(px(5.5))
                                            .rounded_full()
                                            .bg(theme.signal),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.ink)
                                        .child(s.value.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.ink_muted)
                                        .child(s.label.clone()),
                                )
                        })),
                );
            }
            col.into_any_element()
        }

        // 2. Universal ListView brick
        Brick::ListView(vm) => {
            let on_event = on_event.clone();
            render_list_view(
                panel_id,
                vm,
                is_focused,
                has_preview_child,
                interactive,
                allow_hover,
                theme,
                move |lv_ev, window, cx| on_event(BlockEvent::List(lv_ev), window, cx),
            )
        }

        // 3. Meta key-value strip
        Brick::Meta(entries) => div()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(12.0))
            .rounded(px(8.0))
            .bg(theme.inset_bg)
            .children(entries.iter().enumerate().map(|(i, entry)| {
                let mut row = div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(68.0))
                            .flex_none()
                            .pt(px(2.0))
                            .truncate()
                            .text_size(px(10.0))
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
                            .min_w_0()
                            .overflow_hidden()
                            .text_size(px(13.0))
                            .line_height(relative(1.4))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.ink)
                            .underline()
                            .when(interactive, |d| {
                                d.cursor_pointer().hover(|s| s.opacity(0.7)).on_click(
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
                            .min_w_0()
                            .overflow_hidden()
                            .text_size(px(13.0))
                            .line_height(relative(1.4))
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

        // 4. Unified Selectable Text brick (Body, Subheading, Quote, Code, Callout)
        Brick::Text(runs) => div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .children(runs.iter().enumerate().map(|(i, run)| {
                let tid = format!("{}-t-{}", bid, i);
                match &run.kind {
                    TextKind::Subheading => div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ink)
                        .child(text_node(
                            tid,
                            run.content.clone(),
                            interactive,
                            selection,
                            theme,
                        ))
                        .into_any_element(),
                    TextKind::Quote => div()
                        .w_full()
                        .min_w_0()
                        .pl(px(12.0))
                        .border_l_2()
                        .border_color(theme.border_preview)
                        .text_size(px(13.5))
                        .line_height(relative(1.55))
                        .text_color(theme.ink_secondary)
                        .child(text_node(
                            tid,
                            run.content.clone(),
                            interactive,
                            selection,
                            theme,
                        ))
                        .into_any_element(),
                    TextKind::Code { language, caption } => div()
                        .w_full()
                        .min_w_0()
                        .rounded(px(8.0))
                        .bg(theme.inset_bg)
                        .border_1()
                        .border_color(theme.border_subtle)
                        .overflow_hidden()
                        .child(
                            div()
                                .px(px(11.0))
                                .py(px(5.0))
                                .border_b_1()
                                .border_color(theme.border_subtle)
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .text_size(px(9.5))
                                .font_family(FONT_MONO)
                                .text_color(theme.ink_muted)
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .child(caption.clone().unwrap_or_else(|| language.clone())),
                                )
                                .child(div().flex_none().child(language.clone())),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .p(px(11.0))
                                .font_family(FONT_MONO)
                                .text_size(px(12.0))
                                .line_height(relative(1.5))
                                .text_color(theme.ink)
                                .child(text_node(
                                    tid,
                                    run.content.clone(),
                                    interactive,
                                    selection,
                                    theme,
                                )),
                        )
                        .into_any_element(),
                    TextKind::Callout(tone) => div()
                        .w_full()
                        .min_w_0()
                        .p(px(11.0))
                        .rounded(px(8.0))
                        .bg(theme.tone_soft_bg(*tone))
                        .border_l_2()
                        .border_color(theme.tone_fg(*tone))
                        .text_size(px(13.0))
                        .line_height(relative(1.5))
                        .text_color(theme.ink)
                        .child(text_node(
                            tid,
                            run.content.clone(),
                            interactive,
                            selection,
                            theme,
                        ))
                        .into_any_element(),
                    TextKind::Body => div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(14.0))
                        .line_height(relative(1.6))
                        .text_color(theme.ink_secondary)
                        .child(text_node(
                            tid,
                            run.content.clone(),
                            interactive,
                            selection,
                            theme,
                        ))
                        .into_any_element(),
                }
            }))
            .into_any_element(),

        // 5. Feed (chronological attributed entries, selectable by default)
        Brick::Feed(entries) => div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .children(entries.iter().enumerate().map(|(i, e)| {
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .p(px(13.0))
                    .rounded(px(9.0))
                    .bg(if e.emphasized {
                        theme.cursor_bg
                    } else {
                        theme.inset_bg
                    })
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .flex()
                                    .flex_row()
                                    .items_baseline()
                                    .gap(px(7.0))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.ink)
                                            .child(e.author.clone()),
                                    )
                                    .when_some(e.role.clone(), |d, role| {
                                        d.child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.0))
                                                .text_color(theme.ink_muted)
                                                .child(role),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(10.5))
                                    .text_color(theme.ink_muted)
                                    .child(e.timestamp.clone()),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(13.5))
                            .line_height(relative(1.58))
                            .text_color(theme.ink)
                            .child(text_node(
                                format!("{}-fd-{}", bid, i),
                                e.body.clone(),
                                interactive,
                                selection,
                                theme,
                            )),
                    )
            }))
            .into_any_element(),

        // 6. Editor (live editable surface with local Cmd+Z / Cmd+Shift+Z)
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
            } else if is_editing_active && interactive {
                format!("{}▏", content)
            } else {
                content.clone()
            };

            div()
                .id(SharedString::from(format!("{}-ed", bid)))
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .rounded(px(9.0))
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
                        .px(px(13.0))
                        .py(px(7.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_editing_active {
                                    theme.ink
                                } else {
                                    theme.ink_muted
                                })
                                .child(if is_editing_active {
                                    format!("{} · TYPING", label)
                                } else {
                                    label.clone()
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(10.5))
                                .font_family(FONT_MONO)
                                .text_color(theme.ink_muted)
                                .child(status.clone()),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .p(px(14.0))
                        .min_h(px(220.0))
                        .text_size(px(14.0))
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
