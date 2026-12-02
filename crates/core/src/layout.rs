//! 12-unit responsive panel geometry, right 1/3 sidebar adaptation, and
//! horizontal camera visibility guarantees.
//!
//! Guarantees:
//! 1. Full viewport = 12 units; panel max width is clamped to 4..=12 units.
//! 2. When open, the Sidebar always occupies the right 1/3 of the viewport.
//! 3. Panels adapt smoothly to the remaining stage width.
//! 4. The focused panel is ALWAYS 100% on screen.
//! 5. When a Preview panel is open, BOTH the focused panel AND the preview
//!    panel are 100% on screen simultaneously.

use crate::panel::PanelWidth;

#[derive(Clone, Debug, PartialEq)]
pub struct PanelPlacement {
    pub index: usize,
    pub x: f32,
    pub width: f32,
    pub requested_units: u8,
    pub is_focused: bool,
    pub is_preview: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StageLayout {
    pub viewport_width: f32,
    pub sidebar_width: f32,
    pub stage_width: f32,
    pub content_width: f32,
    pub camera_x: f32,
    pub max_scroll: f32,
    pub placements: Vec<PanelPlacement>,
}

#[derive(Clone, Copy, Debug)]
pub struct LayoutConfig {
    pub gap: f32,
    pub padding_x: f32,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            gap: 14.0,
            padding_x: 18.0,
        }
    }
}

/// Computes exact panel widths, horizontal offsets, and camera scroll position.
pub fn compute_stage_layout(
    viewport_width: f32,
    sidebar_open: bool,
    panel_widths: &[PanelWidth],
    focused_index: usize,
    preview_index: Option<usize>,
    current_camera_x: f32,
    cfg: LayoutConfig,
) -> StageLayout {
    let viewport_width = viewport_width.max(360.0);
    let sidebar_width = if sidebar_open {
        (viewport_width / 3.0).round()
    } else {
        0.0
    };
    let stage_width = (viewport_width - sidebar_width).max(240.0);
    let usable_stage = (stage_width - cfg.padding_x * 2.0).max(200.0);

    if panel_widths.is_empty() {
        return StageLayout {
            viewport_width,
            sidebar_width,
            stage_width,
            content_width: stage_width,
            camera_x: 0.0,
            max_scroll: 0.0,
            placements: Vec::new(),
        };
    }

    // 12-unit baseline derived from full screen width (minus outer stage margins).
    let full_inner = (viewport_width - cfg.padding_x * 2.0).max(240.0);
    let unit_px = full_inner / 12.0;

    // Initial preferred pixel widths: clamped to usable_stage so no single panel
    // ever overflows the stage (e.g. when the 1/3 right sidebar is open).
    let mut widths: Vec<f32> = panel_widths
        .iter()
        .map(|w| {
            let units = w.units().clamp(PanelWidth::MIN, PanelWidth::MAX) as f32;
            (units * unit_px).min(usable_stage)
        })
        .collect();

    // Guarantee: if focused + preview are both active, BOTH must fit 100% on screen
    // simultaneously inside `usable_stage`.
    if let Some(prev_idx) = preview_index
        && focused_index < widths.len()
        && prev_idx < widths.len()
        && prev_idx != focused_index
    {
        let available_pair = (usable_stage - cfg.gap).max(160.0);
        let pair_sum = widths[focused_index] + widths[prev_idx];
        if pair_sum > available_pair {
            let scale = available_pair / pair_sum;
            let w_focus = (widths[focused_index] * scale).floor();
            let w_preview = (available_pair - w_focus).max(80.0);
            widths[focused_index] = w_focus;
            widths[prev_idx] = w_preview;
        }
    }

    // Lay out linearly left-to-right.
    let mut x = cfg.padding_x;
    let mut placements = Vec::with_capacity(widths.len());
    for (idx, (&width, &pw)) in widths.iter().zip(panel_widths.iter()).enumerate() {
        placements.push(PanelPlacement {
            index: idx,
            x,
            width,
            requested_units: pw.units(),
            is_focused: idx == focused_index,
            is_preview: preview_index == Some(idx),
        });
        x += width;
        if idx + 1 < widths.len() {
            x += cfg.gap;
        }
    }
    let content_width = (x + cfg.padding_x).max(stage_width);
    let max_scroll = (content_width - stage_width).max(0.0);

    // Camera constraint: ensure focused panel (and preview panel if active) stay
    // completely inside `[camera_x + padding_x, camera_x + stage_width - padding_x]`.
    let focused_idx = focused_index.min(placements.len() - 1);
    let mut target_left = placements[focused_idx].x;
    let mut target_right = placements[focused_idx].x + placements[focused_idx].width;

    if let Some(prev_idx) = preview_index
        && prev_idx < placements.len()
    {
        target_left = target_left.min(placements[prev_idx].x);
        target_right = target_right.max(placements[prev_idx].x + placements[prev_idx].width);
    }

    let mut camera_x = current_camera_x.clamp(0.0, max_scroll);
    let visible_left = camera_x + cfg.padding_x;
    let visible_right = camera_x + stage_width - cfg.padding_x;

    if target_left < visible_left {
        camera_x = target_left - cfg.padding_x;
    } else if target_right > visible_right {
        camera_x = target_right - (stage_width - cfg.padding_x);
    }
    camera_x = camera_x.clamp(0.0, max_scroll);

    StageLayout {
        viewport_width,
        sidebar_width,
        stage_width,
        content_width,
        camera_x,
        max_scroll,
        placements,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_width_enforces_4_to_12_bounds() {
        assert_eq!(PanelWidth::new(1).units(), 4);
        assert_eq!(PanelWidth::new(4).units(), 4);
        assert_eq!(PanelWidth::new(7).units(), 7);
        assert_eq!(PanelWidth::new(16).units(), 12);
    }

    #[test]
    fn sidebar_takes_one_third_and_panels_adapt() {
        let layout = compute_stage_layout(
            1200.0,
            true,
            &[PanelWidth::new(12)],
            0,
            None,
            0.0,
            LayoutConfig::default(),
        );
        assert_eq!(layout.sidebar_width, 400.0);
        assert_eq!(layout.stage_width, 800.0);
        // Full-width panel must fit completely inside the 2/3 stage.
        let p0 = &layout.placements[0];
        assert!(p0.x >= layout.camera_x);
        assert!(p0.x + p0.width <= layout.camera_x + layout.stage_width);
    }

    #[test]
    fn focused_and_preview_always_fit_together_even_with_sidebar() {
        let cfg = LayoutConfig::default();
        let layout = compute_stage_layout(
            1440.0,
            true,
            &[PanelWidth::new(6), PanelWidth::new(8), PanelWidth::new(5)],
            0,
            Some(1),
            0.0,
            cfg,
        );
        let p0 = &layout.placements[0];
        let p1 = &layout.placements[1];
        assert!(p0.x >= layout.camera_x + cfg.padding_x - 0.5);
        assert!(p1.x + p1.width <= layout.camera_x + layout.stage_width - cfg.padding_x + 0.5);
    }

    #[test]
    fn camera_scrolls_to_keep_deep_focused_panel_fully_visible() {
        let cfg = LayoutConfig::default();
        let layout = compute_stage_layout(
            1200.0,
            false,
            &[PanelWidth::new(5), PanelWidth::new(6), PanelWidth::new(6)],
            2,
            None,
            0.0,
            cfg,
        );
        let p2 = &layout.placements[2];
        assert!(layout.camera_x > 0.0);
        assert!(p2.x >= layout.camera_x);
        assert!(p2.x + p2.width <= layout.camera_x + layout.stage_width);
    }
}
