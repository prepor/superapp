//! Drag payload for zoomed-out Overview drag-and-drop.
//!
//! Because Overview now zooms THE EXACT SAME live panels directly inside
//! `shell.rs`, this module only defines the crisp floating drag ghost that
//! follows the pointer while relocating a panel (+ its child hierarchy).

use gpui::{Context, FontWeight, Half, Pixels, Point, Render, Window, div, prelude::*, px, size};
use superapp_core::PanelId;

use crate::theme::Theme;

#[derive(Clone, Debug)]
pub struct DragPanelSubtree {
    pub panel_id: PanelId,
    pub title: String,
    pub child_count: usize,
    pub position: Point<Pixels>,
}

impl DragPanelSubtree {
    pub fn at(mut self, position: Point<Pixels>) -> Self {
        self.position = position;
        self
    }
}

impl Render for DragPanelSubtree {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::monochrome();
        let card_size = size(px(210.0), px(48.0));
        let sub = if self.child_count > 0 {
            format!("+{} child · detach parent", self.child_count)
        } else {
            "detach parent".into()
        };

        div()
            .pl(self.position.x - card_size.width.half())
            .pt(self.position.y - card_size.height.half())
            .child(
                div()
                    .w(card_size.width)
                    .h(card_size.height)
                    .px(px(12.0))
                    .rounded(px(8.0))
                    .bg(theme.panel_focused_bg)
                    .border_1()
                    .border_color(theme.border_focused)
                    .shadow(theme.overlay_shadow())
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(1.0))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.ink)
                            .truncate()
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(px(10.0))
                            .text_color(theme.ink_muted)
                            .child(sub),
                    ),
            )
    }
}
