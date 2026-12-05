//! Test-only GPUI layout & media render probe (`test-harness` feature only).
//!
//! Uses a zero-Taffy-node pass-through `LayoutProbeElement` that delegates `request_layout`,
//! `prepaint`, and `paint` directly to its child `AnyElement`, guaranteeing a 100% identical
//! element and layout tree between production and test builds while capturing live bounds and
//! effective `window.content_mask().bounds` clips during real GPUI prepaint passes!

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, Global, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, Window,
};
use superapp_core::PanelId;

use crate::render_rich::ImageViewState;

thread_local! {
    static ACTIVE_FRAME_PROBE: RefCell<Option<DesktopTestProbe>> = const { RefCell::new(None) };
}

#[derive(Clone, Debug)]
pub struct ProbedListRow {
    pub index: usize,
    pub key: String,
    pub is_cursor: bool,
    pub bounds: Bounds<Pixels>,
    pub clip_bounds: Bounds<Pixels>,
}

#[derive(Clone, Debug)]
pub struct ProbedRichImage {
    pub panel_id: PanelId,
    pub hash: String,
    pub state: ImageViewState,
    pub bounds: Bounds<Pixels>,
    pub clip_bounds: Bounds<Pixels>,
}

#[derive(Clone, Debug)]
pub struct ProbedSelectableLink {
    pub block_id: String,
    pub href: String,
    pub bounds: Bounds<Pixels>,
    pub clip_bounds: Bounds<Pixels>,
    pub pointer_cursor: bool,
}

#[derive(Clone, Debug)]
pub struct ProbedCodeCopyButton {
    pub panel_id: PanelId,
    pub block_id: String,
    pub copied: bool,
    pub bounds: Bounds<Pixels>,
    pub clip_bounds: Bounds<Pixels>,
}

#[derive(Default, Clone, Debug)]
pub struct FrameProbeSnapshot {
    /// Effective visible viewport (`bounds.intersect(&window.content_mask().bounds)`) per list panel.
    pub list_viewports: HashMap<PanelId, Bounds<Pixels>>,
    pub list_rows: HashMap<PanelId, Vec<ProbedListRow>>,
    /// Live post-layout bounds of each standard list row's inner content column `(panel_id, row_key)`.
    pub list_row_content_bounds: HashMap<(PanelId, String), Bounds<Pixels>>,
    pub rich_images: Vec<ProbedRichImage>,
    /// Live post-layout bounds of each `SelectableText` inline link segment hitbox and cursor state.
    pub selectable_links: Vec<ProbedSelectableLink>,
    /// Live post-layout bounds of the shared footer bar (for verifying single-line vs wrapped 2-line layout).
    pub footer_bounds: Option<Bounds<Pixels>>,
    /// Live post-layout bounds of rendered footer global-alert pills (verifies strict single-line 24px height).
    pub footer_alert_bounds: Vec<Bounds<Pixels>>,
    /// Live post-layout bounds of each panel's `Brick::Header` (verifies horizontal title alignment across panels).
    pub header_bounds: HashMap<PanelId, Bounds<Pixels>>,
    /// Live post-layout bounds of each `DocBlock::Columns` cell (verifies zero 1-char vertical squishing).
    pub rich_column_bounds: Vec<(PanelId, String, Bounds<Pixels>)>,
    /// Live post-layout bounds and copied state of each `DocBlock::CodeBlock` Copy button.
    pub code_copy_buttons: Vec<ProbedCodeCopyButton>,
}

#[derive(Clone, Default)]
pub struct DesktopTestProbe {
    inner: Arc<Mutex<FrameProbeSnapshot>>,
}

impl Global for DesktopTestProbe {}

impl DesktopTestProbe {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_frame(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.list_viewports.clear();
            g.list_rows.clear();
            g.list_row_content_bounds.clear();
            g.rich_images.clear();
            g.selectable_links.clear();
            g.footer_bounds = None;
            g.footer_alert_bounds.clear();
            g.header_bounds.clear();
            g.rich_column_bounds.clear();
            g.code_copy_buttons.clear();
        }
        ACTIVE_FRAME_PROBE.with(|slot| {
            *slot.borrow_mut() = Some(self.clone());
        });
    }

    pub fn record_footer_bounds(&self, bounds: Bounds<Pixels>) {
        if let Ok(mut g) = self.inner.lock() {
            g.footer_bounds = Some(bounds);
        }
    }

    pub fn record_footer_alert_bounds(&self, bounds: Bounds<Pixels>) {
        if let Ok(mut g) = self.inner.lock() {
            g.footer_alert_bounds.push(bounds);
        }
    }

    pub fn record_header_bounds(&self, panel_id: PanelId, bounds: Bounds<Pixels>) {
        if let Ok(mut g) = self.inner.lock() {
            g.header_bounds.insert(panel_id, bounds);
        }
    }

    pub fn record_rich_column_bounds(&self, panel_id: PanelId, col_id: String, bounds: Bounds<Pixels>) {
        if let Ok(mut g) = self.inner.lock() {
            g.rich_column_bounds.push((panel_id, col_id, bounds));
        }
    }

    pub fn record_list_viewport(
        &self,
        panel_id: PanelId,
        bounds: Bounds<Pixels>,
        clip_bounds: Bounds<Pixels>,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.list_viewports
                .insert(panel_id, bounds.intersect(&clip_bounds));
        }
    }

    pub fn record_list_row(
        &self,
        panel_id: PanelId,
        index: usize,
        key: String,
        is_cursor: bool,
        bounds: Bounds<Pixels>,
        clip_bounds: Bounds<Pixels>,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.list_rows.entry(panel_id).or_default().push(ProbedListRow {
                index,
                key,
                is_cursor,
                bounds,
                clip_bounds,
            });
        }
    }

    pub fn record_list_row_content(
        &self,
        panel_id: PanelId,
        key: String,
        bounds: Bounds<Pixels>,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.list_row_content_bounds.insert((panel_id, key), bounds);
        }
    }

    pub fn record_rich_image(
        &self,
        panel_id: PanelId,
        hash: String,
        state: ImageViewState,
        bounds: Bounds<Pixels>,
        clip_bounds: Bounds<Pixels>,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.rich_images.push(ProbedRichImage {
                panel_id,
                hash,
                state,
                bounds,
                clip_bounds,
            });
        }
    }

    pub fn record_selectable_link(
        &self,
        block_id: String,
        href: String,
        bounds: Bounds<Pixels>,
        clip_bounds: Bounds<Pixels>,
        pointer_cursor: bool,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.selectable_links.push(ProbedSelectableLink {
                block_id,
                href,
                bounds,
                clip_bounds,
                pointer_cursor,
            });
        }
    }

    pub fn record_code_copy_button(
        &self,
        panel_id: PanelId,
        block_id: String,
        copied: bool,
        bounds: Bounds<Pixels>,
        clip_bounds: Bounds<Pixels>,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.code_copy_buttons.push(ProbedCodeCopyButton {
                panel_id,
                block_id,
                copied,
                bounds,
                clip_bounds,
            });
        }
    }

    pub fn snapshot(&self) -> FrameProbeSnapshot {
        self.inner
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

/// Records a `Hidden` inline image directly without inserting ANY extra child into the element tree!
pub fn record_hidden_image(panel_id: PanelId, hash: String) {
    ACTIVE_FRAME_PROBE.with(|slot| {
        if let Some(probe) = slot.borrow().as_ref() {
            probe.record_rich_image(
                panel_id,
                hash,
                ImageViewState::Hidden,
                Bounds::default(),
                Bounds::default(),
            );
        }
    });
}

type PrepaintObserver = Box<dyn FnOnce(Bounds<Pixels>, Bounds<Pixels>, &mut Window, &mut App)>;

/// Zero-Taffy-node pass-through `Element` decorator: forwards `request_layout`, `prepaint`, and
/// `paint` directly to `child` so production and `test-harness` builds share the EXACT SAME
/// Taffy layout tree while exposing post-layout `bounds` and `window.content_mask().bounds`.
pub struct LayoutProbeElement {
    child: AnyElement,
    on_prepaint: Option<PrepaintObserver>,
}

pub fn probe_layout(
    child: AnyElement,
    on_prepaint: impl FnOnce(Bounds<Pixels>, Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> AnyElement {
    LayoutProbeElement {
        child,
        on_prepaint: Some(Box::new(on_prepaint)),
    }
    .into_any_element()
}

impl IntoElement for LayoutProbeElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for LayoutProbeElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.child.prepaint(window, cx);
        let clip_bounds = window.content_mask().bounds;
        if let Some(obs) = self.on_prepaint.take() {
            obs(bounds, clip_bounds, window, cx);
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}
