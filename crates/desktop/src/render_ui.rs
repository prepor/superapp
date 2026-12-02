//! Renderer for the Superapp v2 Universal UI Language.
//!
//! Translates `UiDocument` blocks into sleek, typography-driven GPUI elements
//! with default text selection across every readable surface and zero per-panel
//! action buttons (all panel verbs live in the shared footer).

use gpui::{AnyElement, FontWeight, SharedString, div, prelude::*, px, relative};
use superapp_core::{Block, NavTarget, PanelId, ProseKind, Tone, UiDocument};

use crate::list_widget::{ListWidgetEvent, render_list_view};
use crate::selectable::{SelectableText, SharedSelection};
use crate::theme::{FONT_MONO, FONT_SANS, Theme};

/// Events emitted by interactive blocks inside a panel's universal UI document.
#[derive(Clone, Debug)]
pub enum BlockEvent {
    List(ListWidgetEvent),
    ClickRow {
        panel_id: PanelId,
        row_index: usize,
        open_focused: bool,
    },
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
    theme: &Theme,
    selection: &SharedSelection,
    on_event: F,
) -> Vec<AnyElement>
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    doc.blocks
        .iter()
        .enumerate()
        .map(|(block_idx, block)| {
            render_block(
                panel_id,
                block_idx,
                block,
                is_focused,
                has_preview_child,
                editing_panel == Some(panel_id),
                theme,
                selection,
                on_event.clone(),
            )
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn render_block<F>(
    panel_id: PanelId,
    block_idx: usize,
    block: &Block,
    is_focused: bool,
    has_preview_child: bool,
    is_editing_active: bool,
    theme: &Theme,
    selection: &SharedSelection,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let bid = format!("p{}-b{}", panel_id.0, block_idx);

    match block {
        Block::Hero {
            eyebrow,
            title,
            subtitle,
        } => {
            let mut col = div().flex().flex_col().gap(px(4.0)).mb(px(6.0));
            if let Some(eyebrow) = eyebrow {
                col = col.child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_focused {
                            theme.accent_primary
                        } else {
                            theme.ink_muted
                        })
                        .child(eyebrow.clone()),
                );
            }
            // Windows Phone / Metro signature display heading: oversized, light, airy.
            col = col.child(
                div()
                    .text_size(px(30.0))
                    .line_height(relative(1.12))
                    .font_weight(FontWeight::LIGHT)
                    .text_color(theme.ink)
                    .child(SelectableText::new(
                        format!("{}-title", bid),
                        title.clone(),
                        selection.clone(),
                        theme.selection_bg,
                    )),
            );
            if let Some(sub) = subtitle {
                col = col.child(
                    div()
                        .mt(px(3.0))
                        .text_size(px(13.0))
                        .line_height(relative(1.45))
                        .text_color(theme.ink_secondary)
                        .child(SelectableText::new(
                            format!("{}-sub", bid),
                            sub.clone(),
                            selection.clone(),
                            theme.selection_bg,
                        )),
                );
            }
            col.into_any_element()
        }

        Block::StatStrip(items) => div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(18.0))
            .py(px(6.0))
            .children(items.iter().enumerate().map(|(i, item)| {
                let value_color = if item.tone == Tone::Neutral {
                    theme.ink
                } else {
                    theme.tone_fg(item.tone)
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(
                        div()
                            .text_size(px(26.0))
                            .line_height(relative(1.08))
                            .font_weight(FontWeight::LIGHT)
                            .text_color(value_color)
                            .child(SelectableText::new(
                                format!("{}-stat-{}", bid, i),
                                item.value.clone(),
                                selection.clone(),
                                theme.selection_bg,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_muted)
                            .child(item.label.clone()),
                    )
            }))
            .into_any_element(),

        Block::MetaGrid(entries) => div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(theme.inset_bg)
            .border_1()
            .border_color(theme.border_subtle)
            .children(entries.iter().enumerate().map(|(i, entry)| {
                let mut row = div()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(78.0))
                            .flex_none()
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
                            .id(SharedString::from(format!("{}-meta-link-{}", bid, i)))
                            .flex_1()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.accent_primary)
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .on_click(move |_, window, cx| {
                                on_event(
                                    BlockEvent::OpenLink {
                                        panel_id,
                                        target: target.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            })
                            .child(format!("{} ↗", entry.value)),
                    );
                } else {
                    row = row.child(
                        div()
                            .flex_1()
                            .text_size(px(13.0))
                            .text_color(theme.ink)
                            .child(SelectableText::new(
                                format!("{}-meta-val-{}", bid, i),
                                entry.value.clone(),
                                selection.clone(),
                                theme.selection_bg,
                            )),
                    );
                }
                row
            }))
            .into_any_element(),

        Block::Prose(paragraphs) => div()
            .flex()
            .flex_col()
            .gap(px(11.0))
            .children(paragraphs.iter().enumerate().map(|(i, p)| {
                let pid = format!("{}-p-{}", bid, i);
                match p.kind {
                    ProseKind::Lead => div()
                        .text_size(px(16.0))
                        .line_height(relative(1.5))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.ink)
                        .child(SelectableText::new(
                            pid,
                            p.text.clone(),
                            selection.clone(),
                            theme.selection_bg,
                        ))
                        .into_any_element(),
                    ProseKind::Subheading => div()
                        .mt(px(4.0))
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ink)
                        .child(SelectableText::new(
                            pid,
                            p.text.clone(),
                            selection.clone(),
                            theme.selection_bg,
                        ))
                        .into_any_element(),
                    ProseKind::Quote => div()
                        .pl(px(12.0))
                        .py(px(2.0))
                        .border_l_2()
                        .border_color(theme.border_strong)
                        .text_size(px(13.5))
                        .line_height(relative(1.55))
                        .text_color(theme.ink_secondary)
                        .child(SelectableText::new(
                            pid,
                            p.text.clone(),
                            selection.clone(),
                            theme.selection_bg,
                        ))
                        .into_any_element(),
                    ProseKind::Callout(tone) => div()
                        .p(px(12.0))
                        .rounded(px(10.0))
                        .bg(theme.tone_soft_bg(tone))
                        .border_l_2()
                        .border_color(theme.tone_fg(tone))
                        .text_size(px(13.0))
                        .line_height(relative(1.5))
                        .text_color(theme.ink)
                        .child(SelectableText::new(
                            pid,
                            p.text.clone(),
                            selection.clone(),
                            theme.selection_bg,
                        ))
                        .into_any_element(),
                    ProseKind::Body => div()
                        .text_size(px(14.0))
                        .line_height(relative(1.6))
                        .text_color(theme.ink_secondary)
                        .child(SelectableText::new(
                            pid,
                            p.text.clone(),
                            selection.clone(),
                            theme.selection_bg,
                        ))
                        .into_any_element(),
                }
            }))
            .into_any_element(),

        Block::ListView(vm) => {
            let on_event = on_event.clone();
            render_list_view(
                panel_id,
                vm,
                is_focused,
                has_preview_child,
                theme,
                move |lv_ev, window, cx| on_event(BlockEvent::List(lv_ev), window, cx),
            )
        }

        Block::Checklist { items, selected, .. } => div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .children(items.iter().enumerate().map(|(row_idx, item)| {
                let is_sel = row_idx == *selected;
                let on_event = on_event.clone();
                div()
                    .id(SharedString::from(format!("{}-chk-{}", bid, row_idx)))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(10.0))
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(if is_sel && is_focused {
                        theme.accent_primary_soft
                    } else {
                        theme.inset_bg
                    })
                    .border_1()
                    .border_color(if is_sel && is_focused {
                        theme.accent_primary.opacity(0.35)
                    } else {
                        theme.border_subtle
                    })
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.card_hover_bg))
                    .on_click(move |_, window, cx| {
                        on_event(
                            BlockEvent::ClickRow {
                                panel_id,
                                row_index: row_idx,
                                open_focused: false,
                            },
                            window,
                            cx,
                        );
                    })
                    .child(
                        div()
                            .mt(px(2.0))
                            .w(px(18.0))
                            .h(px(18.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.0))
                            .bg(if item.checked {
                                theme.accent_positive
                            } else {
                                gpui::transparent_black()
                            })
                            .border_1()
                            .border_color(if item.checked {
                                theme.accent_positive
                            } else {
                                theme.border_strong
                            })
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.ink_on_accent)
                            .child(if item.checked { "✓" } else { "" }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if item.checked {
                                                theme.ink_muted
                                            } else {
                                                theme.ink
                                            })
                                            .when(item.checked, |this| this.line_through())
                                            .child(item.label.clone()),
                                    )
                                    .when_some(item.tag.clone(), |this, (tag, tone)| {
                                        this.child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(theme.tone_soft_bg(tone))
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.tone_fg(tone))
                                                .child(tag),
                                        )
                                    }),
                            )
                            .when_some(item.detail.clone(), |this, detail| {
                                this.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme.ink_secondary)
                                        .child(detail),
                                )
                            }),
                    )
            }))
            .into_any_element(),

        Block::Table {
            columns,
            rows,
            selected,
            ..
        } => div()
            .flex()
            .flex_col()
            .rounded(px(10.0))
            .border_1()
            .border_color(theme.border_subtle)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .px(px(12.0))
                    .py(px(8.0))
                    .bg(theme.inset_bg)
                    .border_b_1()
                    .border_color(theme.border)
                    .gap(px(10.0))
                    .children(columns.iter().enumerate().map(|(c_idx, col)| {
                        div()
                            .when(c_idx == 2, |this| this.flex_1())
                            .when(c_idx != 2, |this| this.w(px(105.0)).flex_none())
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_muted)
                            .child(col.to_uppercase())
                    })),
            )
            .children(rows.iter().enumerate().map(|(r_idx, row)| {
                let is_sel = r_idx == *selected;
                let on_event = on_event.clone();
                div()
                    .id(SharedString::from(format!("{}-tr-{}", bid, r_idx)))
                    .flex()
                    .flex_row()
                    .px(px(12.0))
                    .py(px(9.0))
                    .gap(px(10.0))
                    .bg(if is_sel && is_focused {
                        theme.accent_primary_soft
                    } else if is_sel {
                        theme.row_selected_bg
                    } else {
                        gpui::transparent_black()
                    })
                    .border_b_1()
                    .border_color(theme.border_subtle)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.card_hover_bg))
                    .on_click(move |ev, window, cx| {
                        on_event(
                            BlockEvent::ClickRow {
                                panel_id,
                                row_index: r_idx,
                                open_focused: ev.click_count() >= 2,
                            },
                            window,
                            cx,
                        );
                    })
                    .children(row.cells.iter().enumerate().map(|(c_idx, cell)| {
                        div()
                            .when(c_idx == 2, |this| this.flex_1().min_w_0())
                            .when(c_idx != 2, |this| this.w(px(105.0)).flex_none())
                            .text_size(px(12.5))
                            .font_family(if c_idx == 0 { FONT_MONO } else { FONT_SANS })
                            .text_color(if c_idx == 0 {
                                theme.accent_primary
                            } else {
                                theme.ink
                            })
                            .child(SelectableText::new(
                                format!("{}-cell-{}-{}", bid, r_idx, c_idx),
                                cell.clone(),
                                selection.clone(),
                                theme.selection_bg,
                            ))
                    }))
            }))
            .into_any_element(),

        Block::Code {
            language,
            caption,
            content,
        } => div()
            .flex()
            .flex_col()
            .rounded(px(10.0))
            .bg(theme.inset_bg)
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(theme.border_subtle)
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_muted)
                            .child(caption.clone().unwrap_or_else(|| language.clone())),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_family(FONT_MONO)
                            .text_color(theme.ink_muted)
                            .child(language.clone()),
                    ),
            )
            .child(
                div()
                    .p(px(12.0))
                    .font_family(FONT_MONO)
                    .text_size(px(12.0))
                    .line_height(relative(1.55))
                    .text_color(theme.ink)
                    .child(SelectableText::new(
                        format!("{}-code", bid),
                        content.clone(),
                        selection.clone(),
                        theme.selection_bg,
                    )),
            )
            .into_any_element(),

        Block::Editor {
            label,
            content,
            placeholder,
            status,
            ..
        } => {
            let on_event = on_event.clone();
            let display_text = if content.is_empty() {
                placeholder.clone()
            } else if is_editing_active {
                format!("{}▏", content)
            } else {
                content.clone()
            };
            div()
                .id(SharedString::from(format!("{}-editor", bid)))
                .flex()
                .flex_col()
                .rounded(px(12.0))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(if is_editing_active {
                    theme.accent_primary
                } else {
                    theme.border
                })
                .cursor_text()
                .on_click(move |_, window, cx| {
                    on_event(BlockEvent::FocusEditor { panel_id }, window, cx);
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(14.0))
                        .py(px(8.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_editing_active {
                                            theme.accent_primary
                                        } else {
                                            theme.ink_muted
                                        })
                                        .child(label.clone()),
                                )
                                .when(is_editing_active, |this| {
                                    this.child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(theme.accent_primary_soft)
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.accent_primary)
                                            .child("TYPING · ESC TO NAV"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(theme.ink_muted)
                                .child(status.clone()),
                        ),
                )
                .child(
                    div()
                        .p(px(16.0))
                        .min_h(px(210.0))
                        .text_size(px(14.5))
                        .line_height(relative(1.65))
                        .text_color(if content.is_empty() {
                            theme.ink_muted
                        } else {
                            theme.ink
                        })
                        .child(SelectableText::new(
                            format!("{}-ed-text", bid),
                            display_text,
                            selection.clone(),
                            theme.selection_bg,
                        )),
                )
                .into_any_element()
        }

        Block::Timeline(entries) => div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .children(entries.iter().enumerate().map(|(i, e)| {
                let is_accent = e.tone != Tone::Neutral;
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .p(px(14.0))
                    .rounded(px(12.0))
                    .bg(if is_accent {
                        theme.tone_soft_bg(e.tone)
                    } else {
                        theme.inset_bg
                    })
                    .border_1()
                    .border_color(if is_accent {
                        theme.tone_fg(e.tone).opacity(0.28)
                    } else {
                        theme.border_subtle
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_baseline()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.ink)
                                            .child(e.author.clone()),
                                    )
                                    .when_some(e.role.clone(), |this, role| {
                                        this.child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(theme.ink_muted)
                                                .child(role),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.ink_muted)
                                    .child(e.timestamp.clone()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .line_height(relative(1.6))
                            .text_color(theme.ink)
                            .child(SelectableText::new(
                                format!("{}-tl-{}", bid, i),
                                e.body.clone(),
                                selection.clone(),
                                theme.selection_bg,
                            )),
                    )
            }))
            .into_any_element(),

        Block::Divider { label } => div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .my(px(4.0))
            .when_some(label.clone(), |this, text| {
                this.child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ink_muted)
                        .child(text),
                )
            })
            .child(div().flex_1().h(px(1.0)).bg(theme.border_subtle))
            .into_any_element(),
    }
}
