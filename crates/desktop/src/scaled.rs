//! True continuous GPU-scaled GPUI element (`ScaledSubtree`).
//!
//! Lays out and paints its child subtree at its exact native 1:1 size
//! `(source_size.width, source_size.height)` and scales EVERY primitive
//! (quads, rounded corners, borders, underlines, and 1:1 Retina glyphs via
//! GPUI's Metal `TransformationMatrix` + 4-tap RGSS supersampling shader)
//! continuously on the GPU.
//!
//! Zero text reflow, zero stepped font jumps, zero CoreText re-shaping,
//! zero glyph re-rasterization during Overview zoom animations.

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Point, Size, Style, Window,
};

pub struct ScaledSubtree {
    child: AnyElement,
    source_size: Size<Pixels>,
    scale_x: f32,
    scale_y: f32,
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(0.05, 4.0)
    } else {
        1.0
    }
}

impl ScaledSubtree {
    pub fn new(
        child: impl IntoElement,
        source_size: Size<Pixels>,
        scale_x: f32,
        scale_y: f32,
    ) -> Self {
        Self {
            child: child.into_any_element(),
            source_size,
            scale_x: sanitize_scale(scale_x),
            scale_y: sanitize_scale(scale_y),
        }
    }
}

impl IntoElement for ScaledSubtree {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for ScaledSubtree {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = (self.source_size.width * self.scale_x).into();
        style.size.height = (self.source_size.height * self.scale_y).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let source_bounds = Bounds {
            origin: Point::default(),
            size: self.source_size,
        };
        let avail = Size {
            width: AvailableSpace::Definite(self.source_size.width),
            height: AvailableSpace::Definite(self.source_size.height),
        };
        window.with_unclipped_content_mask(
            ContentMask {
                bounds: source_bounds,
            },
            |window| {
                self.child
                    .prepaint_as_root(Point::default(), avail, window, cx);
            },
        );
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let source_bounds = Bounds {
            origin: Point::default(),
            size: self.source_size,
        };
        window.paint_scaled_layer(
            source_bounds,
            bounds.origin,
            self.scale_x,
            self.scale_y,
            |window| {
                self.child.paint(window, cx);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_scale_clamps_non_finite_and_extreme_values() {
        assert_eq!(sanitize_scale(f32::NAN), 1.0);
        assert_eq!(sanitize_scale(f32::INFINITY), 1.0);
        assert_eq!(sanitize_scale(-2.0), 0.05);
        assert_eq!(sanitize_scale(99.0), 4.0);
        assert!((sanitize_scale(0.35) - 0.35).abs() < 1e-6);
    }
}
