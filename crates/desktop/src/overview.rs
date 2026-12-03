//! Multi-column 2D aspect-ratio Overview grid solver (`compute_overview_grid`)
//! and crisp floating drag ghost (`DragPanelSubtree`) for live Overview drag-and-drop.

use gpui::{Context, FontWeight, Half, Pixels, Point, Render, Window, div, prelude::*, px, size};
use superapp_core::PanelId;

use crate::theme::Theme;

#[derive(Clone, Copy, Debug)]
pub struct OverviewGrid {
    pub cols: usize,
    pub target_scale: f32,
    pub tile_w_full: f32,
    pub tile_h_full: f32,
    pub gap: f32,
    pub origin_x: f32,
    pub origin_y: f32,
    pub content_height: f32,
}

/// Computes an optimal multi-column Overview grid where every Locus tile maintains the
/// EXACT aspect ratio of the original screen (`vw : stage_h`), maximizing visible tile size.
pub fn compute_overview_grid(locus_count: usize, vw: f32, stage_h: f32) -> OverviewGrid {
    let vw = if vw.is_finite() { vw.max(360.0) } else { 1440.0 };
    let stage_h = if stage_h.is_finite() {
        stage_h.max(240.0)
    } else {
        800.0
    };
    let total_slots = locus_count.max(1) + 1; // N loci + 1 `+ new locus` drop tile
    let pad_x = 28.0_f32;
    let pad_y = 24.0_f32;
    let gap = 20.0_f32;
    let min_scale = 0.18_f32;
    let max_scale = 0.48_f32;

    // Cap column count so even at `min_scale`, `grid_w` never exceeds `vw`
    // (Overview scrolls vertically, never clips right-edge columns horizontally).
    let max_cols = (((vw - pad_x * 2.0 + gap) / (vw * min_scale + gap)).floor() as usize).max(1);
    let col_limit = total_slots.min(max_cols);

    let mut best_cols = 1usize;
    let mut best_scale = 0.0_f32;
    for cols in 1..=col_limit {
        let rows = total_slots.div_ceil(cols);
        let avail_w = (vw - pad_x * 2.0 - gap * (cols.saturating_sub(1) as f32)).max(120.0);
        let avail_h = (stage_h - pad_y * 2.0 - gap * (rows.saturating_sub(1) as f32)).max(120.0);
        let sc = (avail_w / (cols as f32 * vw)).min(avail_h / (rows as f32 * stage_h));
        if sc > best_scale {
            best_scale = sc;
            best_cols = cols;
        }
    }

    let target_scale = best_scale.clamp(min_scale, max_scale);
    let rows = total_slots.div_ceil(best_cols);
    let tile_w_full = vw * target_scale;
    let tile_h_full = stage_h * target_scale;
    let grid_w = best_cols as f32 * tile_w_full + (best_cols.saturating_sub(1) as f32) * gap;
    let grid_h = rows as f32 * tile_h_full + (rows.saturating_sub(1) as f32) * gap;
    let origin_x = ((vw - grid_w) * 0.5).max(pad_x);
    let origin_y = ((stage_h - grid_h) * 0.5).max(pad_y);
    let content_height = grid_h + pad_y * 2.0;

    OverviewGrid {
        cols: best_cols,
        target_scale,
        tile_w_full,
        tile_h_full,
        gap,
        origin_x,
        origin_y,
        content_height,
    }
}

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

        // Use relative left/top instead of padding so negative offsets near left/top tile
        // edges are never clamped to 0 by Taffy, keeping the ghost locked to the cursor.
        div()
            .relative()
            .left(self.position.x - card_size.width.half())
            .top(self.position.y - card_size.height.half())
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
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_grid_preserves_screen_aspect_ratio_and_handles_many_loci() {
        let vw = 1440.0;
        let sh = 858.0;
        let g = compute_overview_grid(3, vw, sh);
        let tile_ratio = g.tile_w_full / g.tile_h_full;
        assert!((tile_ratio - vw / sh).abs() < 1e-4);
        assert!(g.cols >= 2);

        // Many loci (e.g. 25 at 1440x800) must stay above min scale, never clip horizontally,
        // and grow vertically into scrollable rows.
        let big = compute_overview_grid(25, vw, 800.0);
        assert!(big.target_scale >= 0.18);
        let big_grid_w =
            big.cols as f32 * big.tile_w_full + (big.cols.saturating_sub(1) as f32) * big.gap;
        assert!(
            big_grid_w <= vw,
            "Overview grid_w ({big_grid_w}) must fit horizontally within vw ({vw})"
        );
        assert!(big.content_height > 800.0);

        // Non-finite inputs stay finite
        let safe = compute_overview_grid(0, f32::NAN, f32::INFINITY);
        assert!(safe.tile_w_full.is_finite() && safe.tile_h_full.is_finite());
    }
}
