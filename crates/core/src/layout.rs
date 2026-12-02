//! 12-unit responsive panel geometry, right 1/3 sidebar adaptation, and
//! non-fighting horizontal camera scroll + focus/preview visibility guarantees.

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
            gap: 12.0,
            padding_x: 16.0,
        }
    }
}

/// Computes exact panel widths, horizontal positions, and camera position.
///
/// - When `ensure_focus_visible` is `true` (on focus change, open child, resize,
///   sidebar toggle), `camera_x` shifts minimally so the focused panel (and its
///   preview panel, when open) are 100% inside the visible stage.
/// - When `ensure_focus_visible` is `false` (during normal render after manual
///   trackpad horizontal scrolling), `camera_x` stays freely wherever the user
///   scrolled within `0.0..=max_scroll`!
#[allow(clippy::too_many_arguments)]
pub fn compute_stage_layout(
    viewport_width: f32,
    sidebar_open: bool,
    panel_widths: &[PanelWidth],
    focused_index: usize,
    preview_index: Option<usize>,
    current_camera_x: f32,
    ensure_focus_visible: bool,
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

    // Adapt the 12-unit grid directly to `usable_stage` (when the right 1/3 sidebar is
    // open, EVERY panel adapts uniformly to the remaining 2/3 width!).
    // Sizing each unit off `(usable_stage - gap) / 12.0` guarantees that any parent + child
    // pair summing to <= 12u fits cleanly WITHOUT preview-only squishing — so clicking a
    // preview panel to focus it causes ZERO relayout or width jumps!
    let unit_px = ((usable_stage - cfg.gap).max(160.0)) / 12.0;

    let mut widths: Vec<f32> = panel_widths
        .iter()
        .map(|w| {
            let units = w.units().clamp(PanelWidth::MIN, PanelWidth::MAX);
            if units >= PanelWidth::MAX {
                usable_stage
            } else {
                (units as f32 * unit_px).min(usable_stage)
            }
        })
        .collect();

    // Overflow fallback ONLY if the user explicitly widened focused + preview past 12u total.
    if let Some(prev_idx) = preview_index
        && focused_index < widths.len()
        && prev_idx < widths.len()
        && prev_idx != focused_index
    {
        let available_pair = (usable_stage - cfg.gap).max(160.0);
        let pair_sum = widths[focused_index] + widths[prev_idx];
        if pair_sum > available_pair + 0.5 {
            let scale = available_pair / pair_sum;
            let w_focus = (widths[focused_index] * scale).floor();
            let w_preview = (available_pair - w_focus).max(80.0);
            widths[focused_index] = w_focus;
            widths[prev_idx] = w_preview;
        }
    }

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
    let mut camera_x = current_camera_x.clamp(0.0, max_scroll);

    if ensure_focus_visible {
        let focused_idx = focused_index.min(placements.len() - 1);
        let mut target_left = placements[focused_idx].x;
        let mut target_right = placements[focused_idx].x + placements[focused_idx].width;

        if let Some(prev_idx) = preview_index
            && prev_idx < placements.len()
        {
            target_left = target_left.min(placements[prev_idx].x);
            target_right = target_right.max(placements[prev_idx].x + placements[prev_idx].width);
        }

        let visible_left = camera_x + cfg.padding_x;
        let visible_right = camera_x + stage_width - cfg.padding_x;

        if target_left < visible_left {
            camera_x = target_left - cfg.padding_x;
        } else if target_right > visible_right {
            camera_x = target_right - (stage_width - cfg.padding_x);
        }
        camera_x = camera_x.clamp(0.0, max_scroll);
    }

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
            true,
            LayoutConfig::default(),
        );
        assert_eq!(layout.sidebar_width, 400.0);
        assert_eq!(layout.stage_width, 800.0);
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
            true,
            cfg,
        );
        let p0 = &layout.placements[0];
        let p1 = &layout.placements[1];
        assert!(p0.x >= layout.camera_x + cfg.padding_x - 0.5);
        assert!(p1.x + p1.width <= layout.camera_x + layout.stage_width - cfg.padding_x + 0.5);
    }

    #[test]
    fn manual_horizontal_scroll_is_preserved_without_snapping_back() {
        let cfg = LayoutConfig::default();
        // 3 wide panels totaling > 1200px, focused on panel 0, user manually scrolls to x=260
        let layout = compute_stage_layout(
            1200.0,
            false,
            &[PanelWidth::new(5), PanelWidth::new(6), PanelWidth::new(6)],
            0,
            None,
            260.0,
            false,
            cfg,
        );
        assert!(layout.max_scroll > 260.0);
        assert!((layout.camera_x - 260.0).abs() < 0.01);
    }

    #[test]
    fn focusing_preview_panel_with_sidebar_open_causes_zero_relayout() {
        let cfg = LayoutConfig::default();
        let widths = [PanelWidth::new(5), PanelWidth::new(6)];

        let before = compute_stage_layout(1440.0, true, &widths, 0, Some(1), 0.0, true, cfg);
        let after =
            compute_stage_layout(1440.0, true, &widths, 1, None, before.camera_x, true, cfg);

        assert!((before.placements[0].x - after.placements[0].x).abs() < 0.01);
        assert!((before.placements[0].width - after.placements[0].width).abs() < 0.01);
        assert!((before.placements[1].x - after.placements[1].x).abs() < 0.01);
        assert!((before.placements[1].width - after.placements[1].width).abs() < 0.01);
        assert!((before.camera_x - after.camera_x).abs() < 0.01);
    }
}
