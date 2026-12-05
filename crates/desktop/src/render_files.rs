//! Native GPUI Metal renderers for `Brick::PathBar` and `Brick::FileViewer`:
//! - `PathBar`: clickable breadcrumbs, inline `⌘G` Go To input + Tab completion dropdown,
//!   inline New Dir / Rename prompts, Android/fallback permanent-delete confirmation, refusal banner.
//! - `FileViewer`: Text/Code (`SelectableText`), Image (fit/zoom/pan), continuous PDF canvas
//!   (`hayro` -> BGRA `RenderImage`, clickable links, cross-page text selection & copy),
//!   Video/Audio (`AVPlayer` BGRA `RenderImage` / CoreAudio Opus + scrubbable hairline strip),
//!   and bounded Archive entry listing.
//!
//! 100% native GPUI GPU primitives — zero floating `NSView`s, guaranteed 120 FPS Overview zoom.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, Bounds, CursorStyle, FontWeight, MouseButton, ObjectFit, Pixels, RenderImage,
    ScrollHandle, SharedString, canvas, div, img, prelude::*, px,
};
use superapp_core::{
    FileViewerContent, FileViewerModel, MediaKind, PanelId, PathBarMode, PathBarModel,
    PdfLinkBox, PdfLinkTarget, PdfPageDim, ViewerFitMode, fmt_file_size,
};

use crate::render_ui::BlockEvent;
use crate::selectable::{SelectableText, SharedSelection};
use crate::text_input::{EditableText, SharedCursor};
use crate::theme::{FONT_MONO, Theme};

/// Maximum GPU/CPU raster memory held in `DesktopViewerCache.pdf_pages` (64 MiB LRU;
/// active desired keys are NEVER evicted, preventing thrashing on wide/multi-panel PDFs).
const DESKTOP_PDF_GPU_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Maximum GPU/CPU memory held in `DesktopViewerCache.image_previews` (48 MiB LRU; downsampled
/// <=2048px off-thread and explicitly dropped from Metal atlas on eviction/close/edit).
const DESKTOP_IMAGE_GPU_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;

/// Cached rendered PDF page entry (`BGRA RenderImage`, normalized link boxes, approx RGBA bytes).
pub struct PdfPageRasterEntry {
    pub image: Arc<RenderImage>,
    pub links: Vec<PdfLinkBox>,
    pub byte_size: usize,
}

/// Cached downsampled raster image preview keyed by local path + card revision.
pub struct ImagePreviewEntry {
    pub revision: u64,
    pub image: Arc<RenderImage>,
    pub byte_size: usize,
}

/// Inclusive cross-page PDF selection endpoints (`has_selection` distinguishes active drag/word/all from bare click).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdfSelectionRange {
    pub doc_id: u64,
    pub start_page: usize,
    pub start_glyph: usize,
    pub end_page: usize,
    pub end_glyph: usize,
    pub has_selection: bool,
}

/// Cached GPUI GPU resources for `FileViewer` (true touch-on-read LRU PDF page rasters + links,
/// bounded downsampled image preview cache, active video frame, Metal sprite-atlas drop queue,
/// and per-panel PDF text selection endpoints).
#[derive(Default)]
pub struct DesktopViewerCache {
    /// `(doc_id, page_index, width_bucket)` -> GPUI BGRA `RenderImage` + normalized link boxes.
    pub pdf_pages: HashMap<(u64, usize, u32), PdfPageRasterEntry>,
    pdf_pages_order: RefCell<VecDeque<(u64, usize, u32)>>,
    pdf_pages_bytes: usize,
    /// Keys currently desired by visible PDF panels in the active Locus (NEVER evicted while visible!).
    pub desired_pdf_keys: HashSet<(u64, usize, u32)>,
    /// Negative cache of failed PDF page renders so broken pages never trigger infinite retries.
    pub pdf_failed_pages: HashSet<(u64, usize, u32)>,
    /// Prioritized pending PDF render jobs processed strictly single-flight.
    pub pdf_render_queue: VecDeque<(u64, usize, u32)>,
    /// Key currently rendering on the single-flight PDF background worker.
    pub pdf_active_key: Option<(u64, usize, u32)>,
    /// Actual measured `content_w` recorded during each PDF panel's render (shared with producer).
    pub panel_pdf_widths: RefCell<HashMap<u64, f32>>,
    /// Downsampled <=2048px image previews keyed by `local_path` (evicts via `window.drop_image`).
    pub image_previews: HashMap<String, ImagePreviewEntry>,
    image_previews_order: RefCell<VecDeque<String>>,
    image_previews_bytes: usize,
    /// Paths currently visible in active-Locus image viewer cards (pinned against LRU eviction).
    pub desired_image_paths: HashSet<String>,
    /// Negative cache of failed image decodes `(local_path, revision)`.
    pub image_failed: HashSet<(String, u64)>,
    /// Pending single-flight off-thread image decode jobs `(local_path, revision)`.
    pub image_decode_queue: VecDeque<(String, u64)>,
    pub image_active_key: Option<(String, u64)>,
    /// Active media panel's latest decoded BGRA video frame (swapped in-place without rebuilding layout).
    pub video_frames: HashMap<u64, Arc<RenderImage>>,
    /// Replaced/evicted/closed `RenderImage`s waiting to be freed from GPUI's Metal sprite atlas via `window.drop_image`.
    pub pending_drop_images: Vec<Arc<RenderImage>>,
    /// Active PDF text selection per panel (inclusive glyph indices matching `PdfTextPage::slice_glyphs`).
    pub pdf_selections: HashMap<u64, PdfSelectionRange>,
    /// Live painted viewport bounds of zoomable Image/PDF viewers (shared via `Rc` with paint callbacks).
    pub zoom_viewports: Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>,
    /// Per-panel 2D scroll handles for zoomed image panning.
    pub image_scrolls: RefCell<HashMap<u64, ScrollHandle>>,
    /// Per-panel horizontal scroll handles for zoomed PDF panning.
    pub pdf_hscrolls: RefCell<HashMap<u64, ScrollHandle>>,
    /// Smooth live pinch zoom scale (`1.0..=5.0`) active during a trackpad pinch gesture.
    pub live_pinch_scale: HashMap<u64, f32>,
}

impl DesktopViewerCache {
    pub fn record_pdf_content_width(&self, panel_id: u64, content_w: f32) {
        if content_w.is_finite() && content_w >= 64.0 {
            self.panel_pdf_widths.borrow_mut().insert(panel_id, content_w);
        }
    }

    pub fn image_scroll_handle(&self, panel_id: u64) -> ScrollHandle {
        self.image_scrolls
            .borrow_mut()
            .entry(panel_id)
            .or_default()
            .clone()
    }

    pub fn pdf_hscroll_handle(&self, panel_id: u64) -> ScrollHandle {
        self.pdf_hscrolls
            .borrow_mut()
            .entry(panel_id)
            .or_default()
            .clone()
    }

    /// Effective continuous zoom factor relative to the panel's fitted base size (`1.0` = Fit).
    pub fn effective_zoom_scale(&self, panel_id: u64, fit_mode: ViewerFitMode) -> f32 {
        if let Some(&live) = self.live_pinch_scale.get(&panel_id) {
            return live.clamp(1.0, 5.0);
        }
        match fit_mode {
            ViewerFitMode::FitPage | ViewerFitMode::FitWidth => 1.0,
            ViewerFitMode::ZoomPercent(pct) => (pct.clamp(100, 500) as f32) / 100.0,
        }
    }

    /// Returns the exact cached PDF page raster when available, or falls back to the highest-res
    /// cached bucket for `(doc_id, page_idx)` so pinch-zooming never flashes "Rendering page…".
    pub fn lookup_pdf_page_with_fallback(
        &self,
        doc_id: u64,
        page_idx: usize,
        exact_bucket: u32,
    ) -> Option<&PdfPageRasterEntry> {
        let exact_key = (doc_id, page_idx, exact_bucket);
        if let Some(entry) = self.pdf_pages.get(&exact_key) {
            self.touch_pdf_page(exact_key);
            return Some(entry);
        }
        self.pdf_pages
            .iter()
            .filter(|((d, p, _), _)| *d == doc_id && *p == page_idx)
            .max_by_key(|((_, _, b), _)| *b)
            .map(|(_, entry)| entry)
    }

    /// Touch-on-read LRU bump for rendered PDF pages so visible pages stay hot.
    pub fn touch_pdf_page(&self, key: (u64, usize, u32)) {
        let mut order = self.pdf_pages_order.borrow_mut();
        if order.back() != Some(&key) {
            order.retain(|k| *k != key);
            order.push_back(key);
        }
    }

    /// Evicts oldest NON-desired PDF rasters until cache fits within the 64 MiB GPU budget.
    /// Never evicts keys in `desired_pdf_keys`, making cache thrashing impossible.
    pub fn evict_pdf_pages_over_budget(&mut self, incoming_bytes: usize) {
        let mut order = self.pdf_pages_order.borrow_mut();
        while !self.pdf_pages.is_empty()
            && self.pdf_pages_bytes.saturating_add(incoming_bytes) > DESKTOP_PDF_GPU_CACHE_MAX_BYTES
        {
            let Some(pos) = order.iter().position(|k| !self.desired_pdf_keys.contains(k)) else {
                break;
            };
            let Some(evict_key) = order.remove(pos) else {
                break;
            };
            if let Some(evicted) = self.pdf_pages.remove(&evict_key) {
                self.pdf_pages_bytes = self.pdf_pages_bytes.saturating_sub(evicted.byte_size);
                self.pending_drop_images.push(evicted.image);
            }
        }
    }

    pub fn insert_pdf_page(
        &mut self,
        key: (u64, usize, u32),
        image: Arc<RenderImage>,
        links: Vec<PdfLinkBox>,
        byte_size: usize,
    ) {
        if let Some(old) = self.pdf_pages.remove(&key) {
            self.pdf_pages_bytes = self.pdf_pages_bytes.saturating_sub(old.byte_size);
            self.pdf_pages_order.borrow_mut().retain(|k| *k != key);
            self.pending_drop_images.push(old.image);
        }
        self.evict_pdf_pages_over_budget(byte_size);
        self.pdf_pages_bytes = self.pdf_pages_bytes.saturating_add(byte_size);
        self.pdf_pages.insert(
            key,
            PdfPageRasterEntry {
                image,
                links,
                byte_size,
            },
        );
        self.pdf_pages_order.borrow_mut().push_back(key);
    }

    /// Looks up a cached downsampled image preview and bumps its LRU recency.
    pub fn get_image_preview(&self, local_path: &str) -> Option<Arc<RenderImage>> {
        let entry = self.image_previews.get(local_path)?;
        let mut order = self.image_previews_order.borrow_mut();
        if order.back().map(String::as_str) != Some(local_path) {
            order.retain(|k| k != local_path);
            order.push_back(local_path.to_string());
        }
        Some(entry.image.clone())
    }

    pub fn evict_image_previews_over_budget(&mut self, incoming_bytes: usize) {
        let mut order = self.image_previews_order.borrow_mut();
        while !self.image_previews.is_empty()
            && self.image_previews_bytes.saturating_add(incoming_bytes)
                > DESKTOP_IMAGE_GPU_CACHE_MAX_BYTES
        {
            let Some(pos) = order.iter().position(|p| !self.desired_image_paths.contains(p)) else {
                break;
            };
            let Some(evict_path) = order.remove(pos) else {
                break;
            };
            if let Some(evicted) = self.image_previews.remove(&evict_path) {
                self.image_previews_bytes =
                    self.image_previews_bytes.saturating_sub(evicted.byte_size);
                self.pending_drop_images.push(evicted.image);
            }
        }
    }

    pub fn insert_image_preview(
        &mut self,
        local_path: String,
        revision: u64,
        image: Arc<RenderImage>,
        byte_size: usize,
    ) {
        if let Some(old) = self.image_previews.remove(&local_path) {
            self.image_previews_bytes = self.image_previews_bytes.saturating_sub(old.byte_size);
            self.image_previews_order
                .borrow_mut()
                .retain(|k| k != &local_path);
            self.pending_drop_images.push(old.image);
        }
        self.evict_image_previews_over_budget(byte_size);
        self.image_previews_bytes = self.image_previews_bytes.saturating_add(byte_size);
        self.image_previews.insert(
            local_path.clone(),
            ImagePreviewEntry {
                revision,
                image,
                byte_size,
            },
        );
        self.image_previews_order.borrow_mut().push_back(local_path);
    }

    pub fn insert_video_frame(&mut self, panel_id: u64, frame: Arc<RenderImage>) {
        if let Some(old) = self.video_frames.insert(panel_id, frame) {
            self.pending_drop_images.push(old);
        }
    }

    pub fn remove_video_frame(&mut self, panel_id: u64) {
        if let Some(old) = self.video_frames.remove(&panel_id) {
            self.pending_drop_images.push(old);
        }
    }

    pub fn clear_doc(&mut self, doc_id: u64) {
        self.pdf_pages_order.borrow_mut().retain(|k| k.0 != doc_id);
        self.desired_pdf_keys.retain(|k| k.0 != doc_id);
        let keys_to_remove: Vec<(u64, usize, u32)> = self
            .pdf_pages
            .keys()
            .copied()
            .filter(|k| k.0 == doc_id)
            .collect();
        for k in keys_to_remove {
            if let Some(entry) = self.pdf_pages.remove(&k) {
                self.pdf_pages_bytes = self.pdf_pages_bytes.saturating_sub(entry.byte_size);
                self.pending_drop_images.push(entry.image);
            }
        }
        self.pdf_failed_pages.retain(|k| k.0 != doc_id);
        self.pdf_render_queue.retain(|k| k.0 != doc_id);
        if self.pdf_active_key.is_some_and(|k| k.0 == doc_id) {
            self.pdf_active_key = None;
        }
    }

    pub fn prune_dead(
        &mut self,
        live_panels: &HashSet<u64>,
        live_docs: &HashSet<u64>,
        live_images: &HashSet<String>,
    ) {
        let dead_video: Vec<u64> = self
            .video_frames
            .keys()
            .copied()
            .filter(|pid| !live_panels.contains(pid))
            .collect();
        for pid in dead_video {
            self.remove_video_frame(pid);
        }
        self.pdf_selections.retain(|pid, _| live_panels.contains(pid));
        self.panel_pdf_widths
            .borrow_mut()
            .retain(|pid, _| live_panels.contains(pid));
        self.zoom_viewports
            .borrow_mut()
            .retain(|pid, _| live_panels.contains(pid));
        self.image_scrolls
            .borrow_mut()
            .retain(|pid, _| live_panels.contains(pid));
        self.pdf_hscrolls
            .borrow_mut()
            .retain(|pid, _| live_panels.contains(pid));
        self.live_pinch_scale
            .retain(|pid, _| live_panels.contains(pid));
        let dead_docs: Vec<u64> = self
            .pdf_pages
            .keys()
            .map(|k| k.0)
            .filter(|doc_id| !live_docs.contains(doc_id))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        for doc_id in dead_docs {
            self.clear_doc(doc_id);
        }
        let dead_imgs: Vec<String> = self
            .image_previews
            .keys()
            .filter(|p| !live_images.contains(*p))
            .cloned()
            .collect();
        for path in dead_imgs {
            self.image_previews_order.borrow_mut().retain(|k| k != &path);
            self.desired_image_paths.remove(&path);
            if let Some(old) = self.image_previews.remove(&path) {
                self.image_previews_bytes = self.image_previews_bytes.saturating_sub(old.byte_size);
                self.pending_drop_images.push(old.image);
            }
        }
        self.image_failed.retain(|(p, _)| live_images.contains(p));
        self.image_decode_queue.retain(|(p, _)| live_images.contains(p));
    }

    pub fn drain_drop_images(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.pending_drop_images)
    }

    pub fn bucket_width(px_w: u32) -> u32 {
        let clamped = px_w.clamp(128, 2048);
        clamped.div_ceil(64) * 64
    }
}

/// Base 1.0x PDF page size (Fit Width) used identically by renderer, pinch zoom, and producer.
fn pdf_base_dims(dim: PdfPageDim, content_w: f32) -> (f32, f32) {
    let sw = if dim.width_pt > 0 { dim.width_pt as f32 } else { 612.0 };
    let sh = if dim.height_pt > 0 { dim.height_pt as f32 } else { 792.0 };
    let aspect = sw / sh;
    let pw = content_w.max(64.0);
    let ph = (pw / aspect).max(64.0);
    (pw, ph)
}

/// Shared exact PDF page layout & Retina raster width bucket calculation used identically
/// by BOTH `render_pdf_viewer` and `ensure_visible_pdf_pages_queued` (guarantees zero key mismatch).
pub fn pdf_page_display_and_bucket(
    dim: PdfPageDim,
    content_w: f32,
    fit_mode: ViewerFitMode,
) -> (f32, f32, u32) {
    let (base_pw, base_ph) = pdf_base_dims(dim, content_w);
    let scale = match fit_mode {
        ViewerFitMode::FitPage | ViewerFitMode::FitWidth => 1.0,
        ViewerFitMode::ZoomPercent(pct) => (pct.clamp(100, 500) as f32) / 100.0,
    };
    let pw = (base_pw * scale).max(64.0);
    let ph = (base_ph * scale).max(64.0);
    let bucket = DesktopViewerCache::bucket_width((pw * 2.0).round() as u32);
    (pw, ph, bucket)
}

/// Converts a `superapp_files::PdfRenderedPage` (RGBA8) into a GPUI BGRA `RenderImage`.
pub fn rgba_page_to_render_image(width: u32, height: u32, rgba: &[u8]) -> Option<Arc<RenderImage>> {
    if width == 0 || height == 0 || rgba.len() < (width as usize * height as usize * 4) {
        return None;
    }
    let mut bgra = Vec::with_capacity(width as usize * height as usize * 4);
    for px_chunk in rgba.as_chunks::<4>().0 {
        bgra.push(px_chunk[2]); // B
        bgra.push(px_chunk[1]); // G
        bgra.push(px_chunk[0]); // R
        bgra.push(px_chunk[3]); // A
    }
    let img_buf = image::RgbaImage::from_raw(width, height, bgra)?;
    let frame = image::Frame::new(img_buf);
    Some(Arc::new(RenderImage::new(smallvec::SmallVec::from_elem(
        frame, 1,
    ))))
}

#[allow(clippy::too_many_arguments)]
pub fn render_path_bar<F>(
    panel_id: PanelId,
    model: &PathBarModel,
    interactive: bool,
    is_focused: bool,
    theme: &Theme,
    path_cursor: &SharedCursor,
    on_event: Rc<F>,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let mut wrap = div().flex_none().flex().flex_col().gap(px(6.0)).w_full();

    match &model.mode {
        PathBarMode::Breadcrumbs => {
            if !model.crumbs.is_empty() || model.sort_label.is_some() {
                let mut row = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .pb(px(6.0))
                    .border_b_1()
                    .border_color(theme.border_subtle);

                let mut crumbs_row = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden();

                let last_idx = model.crumbs.len().saturating_sub(1);
                for (idx, crumb) in model.crumbs.iter().enumerate() {
                    if idx > 0 {
                        crumbs_row = crumbs_row.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.ink_muted)
                                .child("/"),
                        );
                    }
                    let is_last = idx == last_idx;
                    let target_path = crumb.path.clone();
                    let ev = on_event.clone();
                    let mut seg = div()
                        .id(SharedString::from(format!("crumb-{}-{}", panel_id.0, idx)))
                        .text_size(px(12.0))
                        .font_weight(if is_last {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_last {
                            theme.ink
                        } else {
                            theme.ink_secondary
                        })
                        .whitespace_nowrap();
                    if interactive && !is_last {
                        let hover_ink = theme.ink;
                        seg = seg
                            .cursor(CursorStyle::PointingHand)
                            .border_b_1()
                            .border_color(theme.border)
                            .hover(move |s| s.text_color(hover_ink))
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                cx.stop_propagation();
                                ev(
                                    BlockEvent::FilesNavigateCrumb {
                                        panel_id,
                                        path: target_path.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            });
                    }
                    crumbs_row = crumbs_row.child(seg.child(crumb.label.clone()));
                }

                row = row.child(crumbs_row);

                let mut meta_pills = div().flex().flex_row().items_center().gap(px(6.0)).flex_shrink_0();
                if model.hidden_shown {
                    meta_pills = meta_pills.child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .bg(theme.inset_bg)
                            .text_size(px(10.0))
                            .text_color(theme.ink_secondary)
                            .child(".*"),
                    );
                }
                if let Some(ref sort_lbl) = model.sort_label {
                    meta_pills = meta_pills.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.ink_muted)
                            .whitespace_nowrap()
                            .child(sort_lbl.clone()),
                    );
                }
                row = row.child(meta_pills);
                wrap = wrap.child(row);
            }
        }
        PathBarMode::GoTo {
            input,
            completions,
            selected,
        } => {
            let input_box = render_inline_path_input(
                panel_id,
                "Go to",
                input,
                "~/Downloads or /tmp",
                "Tab complete · ⏎ open · Esc cancel",
                interactive && is_focused,
                theme,
                path_cursor,
                on_event.clone(),
            );
            wrap = wrap.child(input_box);

            if !completions.is_empty() {
                let mut drop = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.panel_focused_bg)
                    .py(px(2.0));
                for (idx, item) in completions.iter().take(8).enumerate() {
                    let is_sel = idx == *selected;
                    let ev = on_event.clone();
                    let row_bg = if is_sel { theme.cursor_bg } else { theme.panel_focused_bg };
                    let hover_bg = theme.hover_bg;
                    let mut row = div()
                        .id(SharedString::from(format!("path-comp-{}-{}", panel_id.0, idx)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(8.0))
                        .py(px(4.0))
                        .bg(row_bg)
                        .hover(move |s| s.bg(hover_bg))
                        .cursor(CursorStyle::PointingHand);
                    if interactive {
                        row = row.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            ev(
                                BlockEvent::FilesAcceptPathCompletion {
                                    panel_id,
                                    index: idx,
                                },
                                window,
                                cx,
                            );
                        });
                    }
                    row = row
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(11.5))
                                .text_color(theme.ink)
                                .child(item.label.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(theme.ink_muted)
                                .child(item.detail.clone()),
                        );
                    drop = drop.child(row);
                }
                wrap = wrap.child(drop);
            }
        }
        PathBarMode::NewDir { input } => {
            wrap = wrap.child(render_inline_path_input(
                panel_id,
                "New folder",
                input,
                "folder name",
                "⏎ create · Esc cancel",
                interactive && is_focused,
                theme,
                path_cursor,
                on_event.clone(),
            ));
        }
        PathBarMode::Rename { input, .. } => {
            wrap = wrap.child(render_inline_path_input(
                panel_id,
                "Rename",
                input,
                "new name",
                "⏎ rename · Esc cancel",
                interactive && is_focused,
                theme,
                path_cursor,
                on_event.clone(),
            ));
        }
        PathBarMode::ConfirmDelete { summary, .. } => {
            let ev_confirm = on_event.clone();
            let ev_cancel = on_event.clone();
            let mut bar = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(theme.alert)
                .bg(theme.inset_bg)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.alert)
                        .child(summary.clone()),
                );
            if interactive {
                bar = bar.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(
                            div()
                                .id(SharedString::from(format!("confirm-del-{}", panel_id.0)))
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .bg(theme.alert)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.ink_inverse)
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                    cx.stop_propagation();
                                    ev_confirm(
                                        BlockEvent::FilesSubmitPathBar { panel_id },
                                        window,
                                        cx,
                                    );
                                })
                                .child("Delete permanently"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("cancel-del-{}", panel_id.0)))
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.panel_focused_bg)
                                .text_size(px(11.0))
                                .text_color(theme.ink)
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                    cx.stop_propagation();
                                    ev_cancel(
                                        BlockEvent::FilesCancelPathBar { panel_id },
                                        window,
                                        cx,
                                    );
                                })
                                .child("Cancel"),
                        ),
                );
            }
            wrap = wrap.child(bar);
        }
    }

    if model.permission_required {
        let ev_perm = on_event.clone();
        let mut perm_box = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(theme.border_focused)
            .bg(theme.inset_bg)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.0))
                    .text_color(theme.ink)
                    .child("All files access is required to browse local storage."),
            );
        if interactive {
            perm_box = perm_box.child(
                div()
                    .id(SharedString::from(format!("grant-files-perm-{}", panel_id.0)))
                    .px(px(9.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .bg(theme.ink)
                    .text_size(px(11.0))
                    .text_color(theme.ink_inverse)
                    .cursor(CursorStyle::PointingHand)
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        ev_perm(
                            BlockEvent::TriggerPanelAction {
                                panel_id,
                                action_id: "files.request_permission".into(),
                            },
                            window,
                            cx,
                        );
                    })
                    .child("Grant Access"),
            );
        }
        wrap = wrap.child(perm_box);
    }

    if let Some(ref msg) = model.status_message {
        wrap = wrap.child(
            div()
                .text_size(px(11.5))
                .text_color(if model.status_is_error {
                    theme.alert
                } else {
                    theme.ink_secondary
                })
                .child(msg.clone()),
        );
    }

    wrap.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_inline_path_input<F>(
    panel_id: PanelId,
    label: &str,
    value: &str,
    placeholder: &str,
    hint: &str,
    active_caret: bool,
    theme: &Theme,
    cursor: &SharedCursor,
    on_event: Rc<F>,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let ev_click = on_event.clone();
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .w_full()
        .child(
            div()
                .id(SharedString::from(format!("path-input-{}", panel_id.0)))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(if active_caret {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.panel_focused_bg)
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    ev_click(BlockEvent::FilesFocusPathBar { panel_id }, window, cx);
                })
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.ink_secondary)
                        .flex_shrink_0()
                        .child(label.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(FONT_MONO)
                        .text_size(px(12.0))
                        .text_color(theme.ink)
                        .child(EditableText::new(
                            format!("files-path-ed-{}", panel_id.0),
                            value.to_string(),
                            Some(SharedString::from(placeholder.to_string())),
                            cursor.clone(),
                            active_caret,
                            theme.text_selection_bg,
                            theme.ink,
                            theme.ink_muted,
                        )),
                ),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(theme.ink_muted)
                .child(hint.to_string()),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_file_viewer<F>(
    panel_id: PanelId,
    model: &FileViewerModel,
    panel_width_px: f32,
    interactive: bool,
    theme: &Theme,
    selection: &SharedSelection,
    viewer_cache: &DesktopViewerCache,
    on_event: Rc<F>,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let content_w = (panel_width_px - 36.0).max(200.0);

    match &model.content {
        FileViewerContent::Loading { label } => div()
            .px(px(10.0))
            .py(px(14.0))
            .rounded(px(5.0))
            .bg(theme.inset_bg)
            .text_size(px(12.0))
            .text_color(theme.ink_muted)
            .child(label.clone())
            .into_any_element(),

        FileViewerContent::Error { message } => div()
            .px(px(10.0))
            .py(px(10.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(theme.alert)
            .bg(theme.inset_bg)
            .text_size(px(12.0))
            .text_color(theme.alert)
            .child(message.clone())
            .into_any_element(),

        FileViewerContent::Empty { message } => div()
            .px(px(10.0))
            .py(px(14.0))
            .rounded(px(5.0))
            .bg(theme.inset_bg)
            .text_size(px(12.0))
            .text_color(theme.ink_secondary)
            .child(message.clone())
            .into_any_element(),

        FileViewerContent::Text {
            content,
            monospace,
            truncated_at,
            total_bytes,
        } => {
            let mut box_el = div().flex().flex_col().gap(px(8.0)).w_full();
            let mut text_wrap = div()
                .w_full()
                .p(px(10.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(theme.border_subtle)
                .bg(if *monospace { theme.inset_bg } else { theme.panel_focused_bg })
                .text_color(theme.ink);
            if *monospace {
                text_wrap = text_wrap.font_family(FONT_MONO).text_size(px(11.5)).line_height(px(17.0));
            } else {
                text_wrap = text_wrap.text_size(px(13.0)).line_height(px(20.0));
            }
            text_wrap = text_wrap.child(SelectableText::new(
                SharedString::from(format!("fv-text-{}", panel_id.0)),
                SharedString::from(content.clone()),
                selection.clone(),
                theme.text_selection_bg,
            ));
            box_el = box_el.child(text_wrap);
            if let Some(shown) = truncated_at {
                box_el = box_el.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child(format!(
                            "Showing first {} of {} — press O to open full file",
                            fmt_file_size(*shown),
                            fmt_file_size(*total_bytes)
                        )),
                );
            }
            box_el.into_any_element()
        }

        FileViewerContent::Image {
            local_path,
            pixel_width,
            pixel_height,
            fit_mode,
        } => {
            let inner_avail_w = (content_w - 12.0).max(64.0);
            let (base_w, base_h) = base_fit_dims(*pixel_width, *pixel_height, inner_avail_w, 520.0);
            let scale = viewer_cache.effective_zoom_scale(panel_id.0, *fit_mode);
            let is_zoomed = scale > 1.005;
            let disp_w = (base_w * scale).max(64.0);
            let disp_h = (base_h * scale).max(64.0);
            let viewport_h = (base_h + 12.0).clamp(160.0, 532.0);
            let zoom_pct = (scale * 100.0).round() as u16;
            let caption = if *pixel_width > 0 && *pixel_height > 0 {
                if is_zoomed {
                    format!("{pixel_width} × {pixel_height} px · {zoom_pct}%")
                } else {
                    format!("{pixel_width} × {pixel_height} px")
                }
            } else if is_zoomed {
                format!("{zoom_pct}%")
            } else {
                String::new()
            };
            let frame_body: AnyElement = if let Some(render_img) =
                viewer_cache.get_image_preview(local_path)
            {
                img(render_img)
                    .w(px(disp_w))
                    .h(px(disp_h))
                    .flex_shrink_0()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            } else {
                let failed = viewer_cache.image_failed.iter().any(|(p, _)| p == local_path);
                div()
                    .w(px(base_w))
                    .h(px(base_h))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.0))
                    .text_color(theme.ink_muted)
                    .child(if failed {
                        "Unable to decode image — press Open"
                    } else {
                        "Loading image…"
                    })
                    .into_any_element()
            };

            let viewports_map = Rc::clone(&viewer_cache.zoom_viewports);
            let img_scroll = viewer_cache.image_scroll_handle(panel_id.0);

            let mut scroll_inner = div()
                .id(SharedString::from(format!("img-vp-{}", panel_id.0)))
                .w_full()
                .h(px(viewport_h));
            if is_zoomed {
                scroll_inner = scroll_inner
                    .overflow_scroll()
                    .track_scroll(&img_scroll)
                    .cursor(CursorStyle::OpenHand)
                    .child(
                        div()
                            .min_w_full()
                            .min_h_full()
                            .p(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(frame_body),
                    );
            } else {
                scroll_inner = scroll_inner
                    .overflow_hidden()
                    .p(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(frame_body);
            }
            if interactive {
                let ev_down = on_event.clone();
                scroll_inner = scroll_inner.on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                    if ev.click_count >= 2 {
                        cx.stop_propagation();
                        ev_down(
                            BlockEvent::FilesViewerToggleZoom {
                                panel_id,
                                x: f32::from(ev.position.x),
                                y: f32::from(ev.position.y),
                            },
                            window,
                            cx,
                        );
                    } else if is_zoomed {
                        cx.stop_propagation();
                        ev_down(
                            BlockEvent::FilesImagePanStart {
                                panel_id,
                                start_x: f32::from(ev.position.x),
                                start_y: f32::from(ev.position.y),
                            },
                            window,
                            cx,
                        );
                    }
                });
            }

            let frame_box = div()
                .relative()
                .w_full()
                .h(px(viewport_h))
                .rounded(px(5.0))
                .border_1()
                .border_color(theme.border_subtle)
                .bg(theme.inset_bg)
                .overflow_hidden()
                .child(scroll_inner)
                .when(interactive, |d| {
                    d.child(
                        canvas(
                            move |bounds, _window, _cx| {
                                let bw: f32 = bounds.size.width.into();
                                let bh: f32 = bounds.size.height.into();
                                if bw > 1.0 && bh > 1.0 {
                                    viewports_map.borrow_mut().insert(panel_id.0, bounds);
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                });

            let mut out = div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .w_full()
                .child(frame_box);
            if !caption.is_empty() {
                out = out.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child(caption),
                );
            }
            out.into_any_element()
        }

        FileViewerContent::Pdf {
            doc_id,
            page_count,
            pages,
            fit_mode,
            current_page,
            copy_progress,
            ..
        } => render_pdf_viewer(
            panel_id,
            *doc_id,
            *page_count,
            pages,
            *fit_mode,
            *current_page,
            copy_progress.as_deref(),
            content_w,
            interactive,
            theme,
            viewer_cache,
            on_event,
        ),

        FileViewerContent::Media {
            media_id,
            kind,
            aspect_ratio,
            playing,
            position_ms,
            duration_ms,
            error,
            ..
        } => render_media_viewer(
            panel_id,
            *media_id,
            *kind,
            *aspect_ratio,
            *playing,
            *position_ms,
            *duration_ms,
            error.as_deref(),
            content_w,
            interactive,
            theme,
            viewer_cache,
            on_event,
        ),

        FileViewerContent::Archive {
            format_label,
            total_entries,
            truncated,
            entries,
        } => {
            let mut col = div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .w_full()
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.ink_secondary)
                        .child(format!(
                            "{format_label} · {} {}",
                            total_entries,
                            if *total_entries == 1 { "entry" } else { "entries" }
                        )),
                );

            let mut table = div()
                .flex()
                .flex_col()
                .w_full()
                .rounded(px(5.0))
                .border_1()
                .border_color(theme.border_subtle)
                .bg(theme.panel_focused_bg);
            for (idx, row) in entries.iter().enumerate() {
                let mut r = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(8.0))
                    .py(px(4.0));
                if idx > 0 {
                    r = r.border_t_1().border_color(theme.border_subtle);
                }
                r = r
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(FONT_MONO)
                            .text_size(px(11.0))
                            .text_color(theme.ink)
                            .whitespace_nowrap()
                            .truncate()
                            .child(row.path.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(FONT_MONO)
                            .text_size(px(10.5))
                            .text_color(theme.ink_muted)
                            .child(if row.is_dir {
                                "—".to_string()
                            } else {
                                fmt_file_size(row.size_bytes)
                            }),
                    );
                table = table.child(r);
            }
            col = col.child(table);
            if *truncated {
                col = col.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child(format!(
                            "Showing first {} of {} entries",
                            entries.len(),
                            total_entries
                        )),
                );
            }
            col.into_any_element()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_pdf_viewer<F>(
    panel_id: PanelId,
    doc_id: u64,
    page_count: usize,
    pages: &[PdfPageDim],
    fit_mode: ViewerFitMode,
    current_page: usize,
    copy_progress: Option<&str>,
    content_w: f32,
    interactive: bool,
    theme: &Theme,
    viewer_cache: &DesktopViewerCache,
    on_event: Rc<F>,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let scale = viewer_cache.effective_zoom_scale(panel_id.0, fit_mode);
    let is_zoomed = scale > 1.005;
    let zoom_pct = (scale * 100.0).round() as u16;
    let page_summary = if is_zoomed {
        format!(
            "Page {} / {} · {zoom_pct}%",
            (current_page + 1).min(page_count.max(1)),
            page_count,
        )
    } else {
        format!(
            "Page {} / {}",
            (current_page + 1).min(page_count.max(1)),
            page_count,
        )
    };

    let mut col = div().relative().flex().flex_col().gap(px(10.0)).w_full();

    // Compact position & copy status bar
    let mut header_bar = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .font_family(FONT_MONO)
                .text_size(px(11.0))
                .text_color(theme.ink_secondary)
                .child(page_summary),
        );
    if let Some(prog) = copy_progress {
        header_bar = header_bar.child(
            div()
                .text_size(px(11.0))
                .text_color(theme.ink_muted)
                .child(prog.to_string()),
        );
    } else if interactive && page_count > 1 {
        let ev_prev = on_event.clone();
        let ev_next = on_event.clone();
        let prev_p = current_page.saturating_sub(1);
        let next_p = (current_page + 1).min(page_count - 1);
        header_bar = header_bar.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .id(SharedString::from(format!("pdf-prev-{}", panel_id.0)))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(theme.border)
                        .text_size(px(10.5))
                        .text_color(theme.ink_secondary)
                        .cursor(CursorStyle::PointingHand)
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            ev_prev(
                                BlockEvent::FilesPdfSelectPage {
                                    panel_id,
                                    page_index: prev_p,
                                },
                                window,
                                cx,
                            );
                        })
                        .child("‹ Prev"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("pdf-next-{}", panel_id.0)))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(theme.border)
                        .text_size(px(10.5))
                        .text_color(theme.ink_secondary)
                        .cursor(CursorStyle::PointingHand)
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            ev_next(
                                BlockEvent::FilesPdfSelectPage {
                                    panel_id,
                                    page_index: next_p,
                                },
                                window,
                                cx,
                            );
                        })
                        .child("Next ›"),
                ),
        );
    }
    col = col.child(header_bar);

    // Record exact measured `content_w` so the background PDF producer uses the EXACT same width bucket!
    viewer_cache.record_pdf_content_width(panel_id.0, content_w);

    // Continuous vertical stack of all PDF pages (respecting mixed sizes & rotations!).
    // Keep rendered window tightly synchronized with producer's `[0, 1, -1]` visible window.
    let render_start = current_page.saturating_sub(1);
    let render_end = (current_page + 2).min(pages.len());

    let mut pages_stack = div()
        .min_w_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(10.0));

    for (idx, dim) in pages.iter().enumerate() {
        let (_committed_pw, _committed_ph, bucket) =
            pdf_page_display_and_bucket(*dim, content_w, fit_mode);
        let (base_pw, base_ph) = pdf_base_dims(*dim, content_w);
        let pw = (base_pw * scale).max(64.0);
        let ph = (base_ph * scale).max(64.0);
        let key = (doc_id, idx, bucket);

        let mut page_box = div()
            .id(SharedString::from(format!("pdf-page-{}-{}-{}", panel_id.0, doc_id, idx)))
            .relative()
            .flex_shrink_0()
            .w(px(pw))
            .h(px(ph))
            .rounded(px(2.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.panel_focused_bg)
            .overflow_hidden();

        if idx >= render_start && idx < render_end {
            if let Some(entry) = viewer_cache.lookup_pdf_page_with_fallback(doc_id, idx, bucket) {
                let render_img = &entry.image;
                let links = &entry.links;
                page_box = page_box.child(
                    img(render_img.clone())
                        .w(px(pw))
                        .h(px(ph))
                        .object_fit(ObjectFit::Fill),
                );
                if interactive {
                    // Overlay clickable link annotations transformed through crop & rotation.
                    for (l_idx, link) in links.iter().enumerate() {
                        let lx = (link.left_bp as f32 / 10_000.0) * pw;
                        let ly = (link.top_bp as f32 / 10_000.0) * ph;
                        let lw = ((link.right_bp.saturating_sub(link.left_bp)) as f32 / 10_000.0) * pw;
                        let lh = ((link.bottom_bp.saturating_sub(link.top_bp)) as f32 / 10_000.0) * ph;
                        if lw < 2.0 || lh < 2.0 {
                            continue;
                        }
                        let ev_link = on_event.clone();
                        let target = link.target.clone();
                        page_box = page_box.child(
                            div()
                                .id(SharedString::from(format!(
                                    "pdf-link-{}-{}-{}-{}",
                                    panel_id.0, doc_id, idx, l_idx
                                )))
                                .absolute()
                                .left(px(lx))
                                .top(px(ly))
                                .w(px(lw))
                                .h(px(lh))
                                .cursor(CursorStyle::PointingHand)
                                .hover(|s| s.border_b_1().border_color(gpui::rgb(0x111111)))
                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                    cx.stop_propagation();
                                    match &target {
                                        PdfLinkTarget::Url(url) => ev_link(
                                            BlockEvent::OpenExternalUrl {
                                                panel_id,
                                                url: url.clone(),
                                            },
                                            window,
                                            cx,
                                        ),
                                        PdfLinkTarget::Page(p) => ev_link(
                                            BlockEvent::FilesPdfSelectPage {
                                                panel_id,
                                                page_index: *p,
                                            },
                                            window,
                                            cx,
                                        ),
                                    }
                                }),
                        );
                    }
                    // Record exact painted page bounds so clicks/drags map to normalized [0..1] page coords
                    // for accurate glyph-level text selection (independent of scroll/camera/sidebar offset).
                    let page_bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
                    let pb_paint = page_bounds.clone();
                    page_box = page_box.child(
                        canvas(
                            move |bounds, _window, _cx| {
                                pb_paint.set(bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    );
                    let ev_down = on_event.clone();
                    let pb_down = page_bounds.clone();
                    page_box = page_box.on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                        let b = pb_down.get();
                        let bw: f32 = b.size.width.into();
                        let bh: f32 = b.size.height.into();
                        let nx = if bw > 1.0 {
                            ((f32::from(ev.position.x) - f32::from(b.origin.x)) / bw).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let ny = if bh > 1.0 {
                            ((f32::from(ev.position.y) - f32::from(b.origin.y)) / bh).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        ev_down(
                            BlockEvent::FilesPdfPointerDown {
                                panel_id,
                                doc_id,
                                page_index: idx,
                                nx,
                                ny,
                                shift: ev.modifiers.shift,
                                click_count: ev.click_count,
                            },
                            window,
                            cx,
                        );
                    });
                    let ev_up = on_event.clone();
                    let pb_up = page_bounds.clone();
                    page_box = page_box.on_mouse_up(MouseButton::Left, move |ev, window, cx| {
                        let b = pb_up.get();
                        let bw: f32 = b.size.width.into();
                        let bh: f32 = b.size.height.into();
                        let nx = if bw > 1.0 {
                            ((f32::from(ev.position.x) - f32::from(b.origin.x)) / bw).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let ny = if bh > 1.0 {
                            ((f32::from(ev.position.y) - f32::from(b.origin.y)) / bh).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        ev_up(
                            BlockEvent::FilesPdfPointerUp {
                                panel_id,
                                doc_id,
                                page_index: idx,
                                nx,
                                ny,
                            },
                            window,
                            cx,
                        );
                    });
                }
            } else if viewer_cache.pdf_failed_pages.contains(&key) {
                page_box = page_box
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.alert)
                            .child(format!("Could not render page {}", idx + 1)),
                    );
            } else {
                page_box = page_box
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.ink_muted)
                            .child(format!("Rendering page {}…", idx + 1)),
                    );
            }
        } else {
            let ev_jump = on_event.clone();
            page_box = page_box
                .flex()
                .items_center()
                .justify_center()
                .cursor(CursorStyle::PointingHand)
                .when(interactive, |d| {
                    d.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        ev_jump(
                            BlockEvent::FilesPdfSelectPage {
                                panel_id,
                                page_index: idx,
                            },
                            window,
                            cx,
                        );
                    })
                })
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child(format!("Page {}", idx + 1)),
                );
        }

        pages_stack = pages_stack.child(page_box);
    }

    let pdf_hscroll = viewer_cache.pdf_hscroll_handle(panel_id.0);
    let viewports_map = Rc::clone(&viewer_cache.zoom_viewports);
    let mut pages_wrap = div()
        .id(SharedString::from(format!("pdf-hscroll-{}", panel_id.0)))
        .relative()
        .w_full();
    if is_zoomed {
        pages_wrap = pages_wrap.overflow_x_scroll().track_scroll(&pdf_hscroll);
    }
    pages_wrap = pages_wrap.child(pages_stack);
    if interactive {
        pages_wrap = pages_wrap.child(
            canvas(
                move |bounds, _window, _cx| {
                    let bw: f32 = bounds.size.width.into();
                    let bh: f32 = bounds.size.height.into();
                    if bw > 1.0 && bh > 1.0 {
                        viewports_map.borrow_mut().insert(panel_id.0, bounds);
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        );
    }

    col = col.child(pages_wrap);

    col.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_media_viewer<F>(
    panel_id: PanelId,
    media_id: u64,
    kind: MediaKind,
    aspect_ratio: Option<(u32, u32)>,
    playing: bool,
    position_ms: u64,
    duration_ms: Option<u64>,
    error: Option<&str>,
    content_w: f32,
    interactive: bool,
    theme: &Theme,
    viewer_cache: &DesktopViewerCache,
    on_event: Rc<F>,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let mut wrap = div().flex().flex_col().gap(px(8.0)).w_full();

    if kind == MediaKind::Video {
        let (ar_w, ar_h) = aspect_ratio.unwrap_or((16, 9));
        let box_h = ((content_w * (ar_h.max(1) as f32)) / (ar_w.max(1) as f32)).clamp(140.0, 440.0);
        let mut video_box = div()
            .w(px(content_w))
            .h(px(box_h))
            .rounded(px(4.0))
            .border_1()
            .border_color(theme.border)
            .bg(gpui::rgb(0x141414))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center();

        if let Some(frame_img) = viewer_cache.video_frames.get(&panel_id.0) {
            video_box = video_box.child(
                img(frame_img.clone())
                    .w(px(content_w))
                    .h(px(box_h))
                    .object_fit(ObjectFit::Contain),
            );
        } else {
            video_box = video_box.child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.ink_muted)
                    .child(if playing { "Loading video…" } else { "Press Y or Play" }),
            );
        }
        wrap = wrap.child(video_box);
    }

    // Monochrome transport strip: Play/Pause + scrubbable hairline + time
    let frac = duration_ms
        .filter(|&d| d > 0)
        .map(|d| (position_ms as f32 / d as f32).clamp(0.0, 1.0))
        .unwrap_or(0.0);
    let track_w = (content_w - 170.0).max(80.0);
    let fill_w = track_w * frac;

    let ev_play = on_event.clone();
    let mut play_btn = div()
        .id(SharedString::from(format!("media-play-{}-{}", panel_id.0, media_id)))
        .px(px(9.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(theme.border_focused)
        .bg(if playing { theme.ink } else { theme.panel_focused_bg })
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if playing { theme.ink_inverse } else { theme.ink })
        .flex_shrink_0();
    if interactive {
        play_btn = play_btn
            .cursor(CursorStyle::PointingHand)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                ev_play(
                    BlockEvent::TriggerPanelAction {
                        panel_id,
                        action_id: "files.media_toggle".into(),
                    },
                    window,
                    cx,
                );
            });
    }
    play_btn = play_btn.child(if playing { "Pause" } else { "Play" });

    // Scrubbable hairline track (18px hit target wrapping crisp 3px monochrome rail + 9px thumb).
    let ev_scrub = on_event.clone();
    let dur_for_scrub = duration_ms.unwrap_or(0);
    let track_bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let tb_paint = track_bounds.clone();
    let thumb_left = (fill_w - 4.5).clamp(0.0, (track_w - 9.0).max(0.0));
    let mut scrub_track = div()
        .id(SharedString::from(format!("media-scrub-{}-{}", panel_id.0, media_id)))
        .relative()
        .w(px(track_w))
        .h(px(18.0))
        .flex()
        .items_center()
        .cursor(CursorStyle::PointingHand)
        .child(
            canvas(
                move |bounds, _window, _cx| {
                    tb_paint.set(bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .relative()
                .w(px(track_w))
                .h(px(3.0))
                .rounded(px(1.5))
                .bg(theme.border)
                .child(
                    div()
                        .w(px(fill_w))
                        .h(px(3.0))
                        .rounded(px(1.5))
                        .bg(theme.ink),
                ),
        )
        .when(dur_for_scrub > 0, |d| {
            d.child(
                div()
                    .absolute()
                    .left(px(thumb_left))
                    .top(px(4.5))
                    .w(px(9.0))
                    .h(px(9.0))
                    .rounded(px(4.5))
                    .bg(theme.ink),
            )
        });
    if interactive && dur_for_scrub > 0 {
        scrub_track = scrub_track.on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            cx.stop_propagation();
            let b = track_bounds.get();
            let bw: f32 = b.size.width.into();
            let left_x: f32 = b.origin.x.into();
            let eff_w = if bw > 1.0 { bw } else { track_w.max(1.0) };
            let ratio = ((f32::from(ev.position.x) - left_x) / eff_w).clamp(0.0, 1.0);
            let target_ms = (dur_for_scrub as f64 * ratio as f64).round() as u64;
            ev_scrub(
                BlockEvent::FilesMediaScrubStart {
                    panel_id,
                    track_left_x: left_x,
                    track_width: eff_w,
                    duration_ms: dur_for_scrub,
                    position_ms: target_ms,
                },
                window,
                cx,
            );
        });
    }

    let time_label = match duration_ms {
        Some(d) if d > 0 => format!("{} / {}", fmt_duration(position_ms), fmt_duration(d)),
        _ => fmt_duration(position_ms),
    };

    let strip = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(5.0))
        .border_1()
        .border_color(theme.border_subtle)
        .bg(theme.inset_bg)
        .child(play_btn)
        .child(scrub_track)
        .child(
            div()
                .font_family(FONT_MONO)
                .text_size(px(11.0))
                .text_color(theme.ink_secondary)
                .flex_shrink_0()
                .child(time_label),
        );

    wrap = wrap.child(strip);
    if let Some(err) = error {
        wrap = wrap.child(
            div()
                .text_size(px(11.5))
                .text_color(theme.alert)
                .child(err.to_string()),
        );
    }
    wrap.into_any_element()
}

fn base_fit_dims(src_w: u32, src_h: u32, avail_w: f32, max_fit_h: f32) -> (f32, f32) {
    let sw = if src_w > 0 { src_w as f32 } else { 612.0 };
    let sh = if src_h > 0 { src_h as f32 } else { 792.0 };
    let aspect = sw / sh;
    let mut w = avail_w.max(64.0);
    let mut h = w / aspect;
    if h > max_fit_h {
        h = max_fit_h.max(64.0);
        w = h * aspect;
    }
    (w.max(64.0), h.max(64.0))
}

fn fmt_duration(ms: u64) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_render_image() -> Arc<RenderImage> {
        let buf = image::RgbaImage::from_raw(2, 2, vec![255; 16]).unwrap();
        Arc::new(RenderImage::new(smallvec::SmallVec::from_elem(
            image::Frame::new(buf),
            1,
        )))
    }

    #[test]
    fn desktop_viewer_cache_never_evicts_desired_pdf_pages_and_drops_evicted_images() {
        let mut cache = DesktopViewerCache::default();
        let k0 = (1, 0, 1856);
        let k1 = (1, 1, 1856);
        let k2 = (1, 2, 1856);
        let k3 = (1, 3, 1856);
        // Simulate 4 wide pages @ 22 MiB each (= 88 MiB > 64 MiB cap):
        // With k1, k2, k3 pinned as desired, inserting k3 evicts k0 (non-desired) and NEVER evicts k1/k2/k3!
        cache.desired_pdf_keys.insert(k1);
        cache.desired_pdf_keys.insert(k2);
        cache.desired_pdf_keys.insert(k3);
        cache.insert_pdf_page(k0, tiny_render_image(), vec![], 22 * 1024 * 1024);
        cache.insert_pdf_page(k1, tiny_render_image(), vec![], 22 * 1024 * 1024);
        cache.insert_pdf_page(k2, tiny_render_image(), vec![], 22 * 1024 * 1024);
        cache.insert_pdf_page(k3, tiny_render_image(), vec![], 22 * 1024 * 1024);

        assert!(!cache.pdf_pages.contains_key(&k0), "non-desired page must be evicted");
        assert!(cache.pdf_pages.contains_key(&k1), "desired page k1 must NOT be evicted");
        assert!(cache.pdf_pages.contains_key(&k2), "desired page k2 must NOT be evicted");
        assert!(cache.pdf_pages.contains_key(&k3), "desired page k3 must NOT be evicted");
        assert_eq!(
            cache.drain_drop_images().len(),
            1,
            "evicted RenderImage must be queued for window.drop_image()"
        );
    }
}
