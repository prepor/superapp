//! Responsive panel geometry for both Desktop (12-unit strip + right 1/3 sidebar +
//! non-fighting horizontal camera scroll) and Galaxy Fold 8 (`FoldPosture`: Cover
//! `1 × 4u` / Inner `2 × 4u` across hinge).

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
    let viewport_width = if viewport_width.is_finite() {
        viewport_width.max(360.0)
    } else {
        1280.0
    };
    let gap = if cfg.gap.is_finite() {
        cfg.gap.max(0.0)
    } else {
        12.0
    };
    let padding_x = if cfg.padding_x.is_finite() {
        cfg.padding_x.max(0.0)
    } else {
        16.0
    };
    let current_camera_x = if current_camera_x.is_finite() {
        current_camera_x
    } else {
        0.0
    };
    let sidebar_width = if sidebar_open {
        (viewport_width / 3.0).round()
    } else {
        0.0
    };
    let stage_width = (viewport_width - sidebar_width).max(240.0);
    let usable_stage = (stage_width - padding_x * 2.0).max(200.0);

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

    let focused_idx = focused_index.min(panel_widths.len() - 1);

    // Adapt the 12-unit grid directly to `usable_stage` (when the right 1/3 sidebar is
    // open, EVERY panel adapts uniformly to the remaining 2/3 width!).
    // Sizing each unit off `(usable_stage - gap) / 12.0` guarantees that any parent + child
    // pair summing to <= 12u fits cleanly WITHOUT preview-only squishing — so clicking a
    // preview panel to focus it causes ZERO relayout or width jumps!
    let unit_px = ((usable_stage - gap).max(160.0)) / 12.0;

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
        && prev_idx < widths.len()
        && prev_idx != focused_idx
    {
        let available_pair = (usable_stage - gap).max(160.0);
        let pair_sum = widths[focused_idx] + widths[prev_idx];
        if pair_sum > available_pair + 0.5 {
            let scale = available_pair / pair_sum;
            let min_side = (available_pair * 0.35).min(80.0).floor();
            let mut w_focus = (widths[focused_idx] * scale).floor().max(min_side);
            let mut w_preview = (available_pair - w_focus).floor();
            if w_preview < min_side {
                w_preview = min_side;
                w_focus = (available_pair - w_preview).max(0.0);
            }
            widths[focused_idx] = w_focus;
            widths[prev_idx] = w_preview;
        }
    }

    let mut x = padding_x;
    let mut placements = Vec::with_capacity(widths.len());
    for (idx, (&width, &pw)) in widths.iter().zip(panel_widths.iter()).enumerate() {
        placements.push(PanelPlacement {
            index: idx,
            x,
            width,
            requested_units: pw.units(),
            is_focused: idx == focused_idx,
            is_preview: preview_index == Some(idx) && idx != focused_idx,
        });
        x += width;
        if idx + 1 < widths.len() {
            x += gap;
        }
    }

    let content_width = (x + padding_x).max(stage_width);
    let max_scroll = (content_width - stage_width).max(0.0);
    let mut camera_x = current_camera_x.clamp(0.0, max_scroll);

    if ensure_focus_visible {
        let mut target_left = placements[focused_idx].x;
        let mut target_right = placements[focused_idx].x + placements[focused_idx].width;

        if let Some(prev_idx) = preview_index
            && prev_idx < placements.len()
        {
            target_left = target_left.min(placements[prev_idx].x);
            target_right = target_right.max(placements[prev_idx].x + placements[prev_idx].width);
        }

        let visible_left = camera_x + padding_x;
        let visible_right = camera_x + stage_width - padding_x;

        if target_left < visible_left {
            camera_x = target_left - padding_x;
        } else if target_right > visible_right {
            camera_x = target_right - (stage_width - padding_x);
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

/// Galaxy Fold 8 display posture in 4-unit (`1/3` desktop) grid slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FoldPosture {
    /// Outer cover display: 1 × 4-unit minimal panel slot.
    CoverSingleSlot,
    /// Inner unfolded display: 2 × 4-unit panel slots straddling the center hinge.
    InnerDualSlot,
}

/// Computed foldable stage geometry for Galaxy Fold 8 (Cover 1×4u vs Inner 2×4u).
#[derive(Clone, Debug, PartialEq)]
pub struct FoldStageLayout {
    pub posture: FoldPosture,
    pub slot_width: f32,
    pub visible_slots: usize,
    pub sidebar_width: f32,
    /// True on Cover (full-width right slide-in sheet); false on Inner (right 4u split slot).
    pub sidebar_overlays_main: bool,
    /// First Main panel index aligned to the left edge of the visible stage.
    pub leading_main_index: usize,
}

/// Computes exact Galaxy Fold 8 slot geometry for Cover (`1×4u`) and Inner (`2×4u`) screens.
///
/// - **Cover (`CoverSingleSlot`)**: 1 × 4u panel fills the viewport; Sidebar slides in from the
///   right edge as a full-width 4u sheet (`sidebar_overlays_main = true`).
/// - **Inner (`InnerDualSlot`)**: 2 × 4u slots (`(viewport - 2*padding - hinge_gap) / 2`) sit
///   cleanly on either side of the fold crease. When Sidebar is open, it occupies the right 4u
///   slot (`4u Main | 4u Sidebar`), pushing Main right-to-left; when closed, Focused + Preview
///   occupy the 2 × 4u slots cleanly (`4u Focused | 4u Preview`).
#[allow(clippy::too_many_arguments)]
pub fn compute_fold_stage_layout(
    viewport_width: f32,
    posture: FoldPosture,
    sidebar_open: bool,
    main_panel_count: usize,
    focused_index: usize,
    preview_index: Option<usize>,
    hinge_gap: f32,
    padding_x: f32,
) -> FoldStageLayout {
    let vw = if viewport_width.is_finite() {
        viewport_width.max(320.0)
    } else {
        412.0
    };
    let padding_x = if padding_x.is_finite() {
        padding_x.clamp(0.0, vw * 0.25)
    } else {
        12.0
    };
    let inner_w = (vw - padding_x * 2.0).max(200.0);
    match posture {
        FoldPosture::CoverSingleSlot => {
            let leading = if main_panel_count == 0 {
                0
            } else {
                focused_index.min(main_panel_count - 1)
            };
            FoldStageLayout {
                posture,
                slot_width: inner_w,
                visible_slots: 1,
                sidebar_width: if sidebar_open { vw } else { 0.0 },
                sidebar_overlays_main: true,
                leading_main_index: leading,
            }
        }
        FoldPosture::InnerDualSlot => {
            let gap = if hinge_gap.is_finite() {
                hinge_gap.clamp(8.0, (inner_w * 0.25).max(8.0))
            } else {
                12.0
            };
            let slot_w = ((inner_w - gap) * 0.5).max(1.0);
            let visible_main_slots = if sidebar_open { 1 } else { 2 };
            let leading = if main_panel_count == 0 {
                0
            } else if visible_main_slots == 1 {
                focused_index.min(main_panel_count - 1)
            } else if let Some(prev) = preview_index
                && prev < main_panel_count
                && prev == focused_index + 1
            {
                focused_index
            } else {
                // Keep focused panel visible; if it's the rightmost panel of >=2, show parent on left + focused on right.
                focused_index
                    .saturating_sub(1)
                    .min(main_panel_count.saturating_sub(2))
            };
            FoldStageLayout {
                posture,
                slot_width: slot_w,
                visible_slots: visible_main_slots,
                sidebar_width: if sidebar_open { slot_w + gap + padding_x } else { 0.0 },
                sidebar_overlays_main: false,
                leading_main_index: leading,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_cover_is_single_4u_slot_and_overlay_sidebar() {
        let lay = compute_fold_stage_layout(
            412.0,
            FoldPosture::CoverSingleSlot,
            true,
            3,
            1,
            Some(2),
            12.0,
            12.0,
        );
        assert_eq!(lay.visible_slots, 1);
        assert!(lay.sidebar_overlays_main);
        assert_eq!(lay.leading_main_index, 1);
        assert!((lay.slot_width - 388.0).abs() < 0.01);
        assert!((lay.sidebar_width - 412.0).abs() < 0.01);
    }

    #[test]
    fn fold_inner_is_dual_4u_slots_and_sidebar_takes_right_slot() {
        let closed = compute_fold_stage_layout(
            852.0,
            FoldPosture::InnerDualSlot,
            false,
            3,
            0,
            Some(1),
            12.0,
            12.0,
        );
        assert_eq!(closed.visible_slots, 2);
        assert!(!closed.sidebar_overlays_main);
        assert_eq!(closed.leading_main_index, 0);
        assert!((closed.slot_width - 408.0).abs() < 0.01);

        let open = compute_fold_stage_layout(
            852.0,
            FoldPosture::InnerDualSlot,
            true,
            3,
            1,
            Some(2),
            12.0,
            12.0,
        );
        assert_eq!(open.visible_slots, 1);
        assert!(!open.sidebar_overlays_main);
        assert_eq!(open.leading_main_index, 1);
        assert!((open.slot_width - 408.0).abs() < 0.01);
    }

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

    #[test]
    fn narrow_viewport_with_wide_preview_pair_stays_within_stage() {
        let cfg = LayoutConfig::default();
        let layout = compute_stage_layout(
            360.0,
            true,
            &[PanelWidth::new(12), PanelWidth::new(4)],
            0,
            Some(1),
            0.0,
            true,
            cfg,
        );
        let p0 = &layout.placements[0];
        let p1 = &layout.placements[1];
        assert!(p0.width + p1.width + cfg.gap <= layout.stage_width - cfg.padding_x * 2.0 + 0.5);
        assert!(p1.x + p1.width <= layout.camera_x + layout.stage_width - cfg.padding_x + 0.5);
    }

    #[test]
    fn non_finite_inputs_and_oob_focus_produce_valid_layout() {
        let layout = compute_stage_layout(
            f32::NAN,
            false,
            &[PanelWidth::new(6)],
            99,
            None,
            f32::INFINITY,
            true,
            LayoutConfig::default(),
        );
        assert!(layout.viewport_width.is_finite());
        assert!(layout.camera_x.is_finite());
        assert!(layout.placements[0].is_focused);

        let empty = compute_stage_layout(
            f32::INFINITY,
            true,
            &[],
            0,
            None,
            f32::NAN,
            true,
            LayoutConfig::default(),
        );
        assert!(empty.placements.is_empty());
        assert!(empty.camera_x.is_finite());

        let fold = compute_fold_stage_layout(
            320.0,
            FoldPosture::InnerDualSlot,
            false,
            0,
            5,
            None,
            12.0,
            12.0,
        );
        assert!(fold.slot_width * 2.0 + 12.0 <= 320.0);
        assert_eq!(fold.leading_main_index, 0);
    }
}
