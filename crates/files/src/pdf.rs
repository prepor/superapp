//! Pure-Rust PDF parsing, prioritized page rasterization (96 MiB LRU), on-demand Unicode text
//! extraction (8 MiB / 64-page LRU, 2 MiB per-page cap), cross-page copy (8 MiB cap), and link
//! annotation resolution built on `hayro`.
//!
//! Shared identically between macOS GPUI and Android Galaxy Fold 8 JNI.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use hayro::hayro_interpret::{
    self as interp, TransformExt, font::Glyph, hayro_cmap::BfString,
};
use hayro::hayro_syntax::object::{
    Array, Dict, Name, Object, Rect as PdfRect, String as PdfString,
};
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::vello_cpu::kurbo::{Affine, BezPath, Point, Rect, Shape};
use hayro::{RenderCache, RenderSettings};

use superapp_core::{PdfLinkBox, PdfLinkTarget, PdfPageDim};

/// Maximum PDF file size opened for viewing (64 MiB).
pub const PDF_PREVIEW_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Maximum rasterized bitmap cache across all open PDF documents (96 MiB).
pub const PDF_BITMAP_CACHE_BYTES: usize = 96 * 1024 * 1024;
/// Maximum single rendered page bitmap (32 MiB; edge <= 4096 px).
pub const PDF_MAX_PAGE_RGBA_BYTES: usize = 32 * 1024 * 1024;
pub const PDF_MAX_PAGE_EDGE: u16 = 4096;
/// Maximum memory for one extracted text page (2 MiB).
pub const PDF_TEXT_PAGE_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Maximum cached text extraction across pages (8 MiB / 64 pages).
pub const PDF_TEXT_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;
pub const PDF_TEXT_CACHE_MAX_PAGES: usize = 64;
/// Maximum UTF-8 output for cross-page copy (8 MiB).
pub const PDF_COPY_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Rendered PDF page bitmap in straight RGBA8 (`width * height * 4` bytes) plus clickable links.
#[derive(Clone, Debug)]
pub struct PdfRenderedPage {
    pub page_index: usize,
    pub width: u32,
    pub height: u32,
    /// Straight premultiplied-free RGBA8 bytes (length = `width * height * 4`).
    pub rgba: Vec<u8>,
    pub links: Vec<PdfLinkBox>,
}

impl PdfRenderedPage {
    pub fn byte_size(&self) -> usize {
        self.rgba.len() + self.links.len() * std::mem::size_of::<PdfLinkBox>()
    }
}

/// One extracted Unicode glyph mapped to normalized `[0..1]` rendered-page coordinates.
#[derive(Clone, Debug)]
pub struct PdfTextGlyph {
    pub range: Range<usize>,
    /// Corners in reading order: top-left, top-right, bottom-right, bottom-left.
    pub quad: [[f64; 2]; 4],
}

/// Extracted Unicode text, glyph quads, and line hitboxes for one PDF page.
#[derive(Clone, Debug, Default)]
pub struct PdfTextPage {
    pub text: String,
    pub glyphs: Vec<PdfTextGlyph>,
    /// Normalized `[left, top, right, bottom]` line bounds for fast hit-testing.
    pub lines: Vec<[f64; 4]>,
    pub error: Option<String>,
}

impl PdfTextPage {
    fn failed(msg: String) -> Self {
        Self {
            error: Some(msg),
            ..Self::default()
        }
    }

    pub fn byte_size(&self) -> usize {
        self.text.capacity()
            + self.glyphs.capacity() * std::mem::size_of::<PdfTextGlyph>()
            + self.lines.capacity() * std::mem::size_of::<[f64; 4]>()
            + self.error.as_ref().map_or(0, String::capacity)
    }

    /// Hit-tests a normalized `(nx, ny)` point in `[0..1]` and returns the nearest glyph index.
    pub fn hit_test_glyph(&self, nx: f64, ny: f64) -> Option<usize> {
        if self.glyphs.is_empty() {
            return None;
        }
        let mut best: Option<(usize, f64)> = None;
        for (idx, g) in self.glyphs.iter().enumerate() {
            let min_x = g.quad.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
            let max_x = g.quad.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
            let min_y = g.quad.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
            let max_y = g.quad.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
            if nx >= min_x && nx <= max_x && ny >= min_y && ny <= max_y {
                return Some(idx);
            }
            let cx = (min_x + max_x) * 0.5;
            let cy = (min_y + max_y) * 0.5;
            // Weight vertical distance slightly higher so dragging along a line stays on that line.
            let dx = nx - cx;
            let dy = (ny - cy) * 2.5;
            let d2 = dx * dx + dy * dy;
            if best.is_none_or(|(_, b)| d2 < b) {
                best = Some((idx, d2));
            }
        }
        best.map(|(idx, _)| idx)
    }

    /// Extracts UTF-8 text between two glyph indices on this page (inclusive).
    pub fn slice_glyphs(&self, start_glyph: usize, end_glyph: usize) -> &str {
        if self.glyphs.is_empty() {
            return "";
        }
        let lo = start_glyph.min(end_glyph).min(self.glyphs.len() - 1);
        let hi = start_glyph.max(end_glyph).min(self.glyphs.len() - 1);
        let b_start = self.glyphs[lo].range.start;
        let b_end = self.glyphs[hi].range.end;
        self.text.get(b_start..b_end).unwrap_or("")
    }

    fn push(&mut self, text: &str, sep: &str, quad: [[f64; 2]; 4]) -> bool {
        let new_line = self.lines.is_empty() || sep == "\n";
        let grow = |cur: usize, need: usize| {
            if need > cur {
                need.max(cur * 2).max(16)
            } else {
                cur
            }
        };
        let next_text_cap = grow(self.text.capacity(), self.text.len() + sep.len() + text.len());
        let next_glyph_cap = grow(self.glyphs.capacity(), self.glyphs.len() + 1);
        let next_line_cap = grow(self.lines.capacity(), self.lines.len() + usize::from(new_line));
        let est = next_text_cap
            + next_glyph_cap * std::mem::size_of::<PdfTextGlyph>()
            + next_line_cap * std::mem::size_of::<[f64; 4]>();
        if est > PDF_TEXT_PAGE_MAX_BYTES {
            return false;
        }
        self.text.push_str(sep);
        let start = self.text.len();
        self.text.push_str(text);
        self.glyphs.push(PdfTextGlyph {
            range: start..self.text.len(),
            quad,
        });
        let bounds = quad.iter().fold(
            [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
            |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])],
        );
        if new_line {
            self.lines.push(bounds);
        } else if let Some(last) = self.lines.last_mut() {
            *last = [
                last[0].min(bounds[0]),
                last[1].min(bounds[1]),
                last[2].max(bounds[2]),
                last[3].max(bounds[3]),
            ];
        }
        true
    }
}

/// A parsed PDF document safe to share across render/text workers (`hayro::Pdf` is `Send + Sync`).
pub struct PdfDoc {
    pdf: Pdf,
    pages: Vec<PdfPageDim>,
}

impl PdfDoc {
    pub fn open(bytes: Vec<u8>) -> Result<Self, String> {
        if bytes.len() > PDF_PREVIEW_MAX_BYTES {
            return Err("PDF is too large to preview (64 MB maximum)".into());
        }
        let pdf = Pdf::new(bytes).map_err(|err| match err {
            LoadPdfError::Decryption(_) => {
                "This PDF is password-protected; open it with the system viewer".to_string()
            }
            LoadPdfError::Invalid => {
                "Could not read this PDF; the file may be damaged".to_string()
            }
        })?;
        if pdf.pages().is_empty() {
            return Err("This PDF has no pages".into());
        }
        let pages = pdf
            .pages()
            .iter()
            .map(|p| {
                let (w, h) = p.render_dimensions();
                if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
                    PdfPageDim {
                        width_pt: w.ceil() as u32,
                        height_pt: h.ceil() as u32,
                    }
                } else {
                    PdfPageDim {
                        width_pt: 612,
                        height_pt: 792,
                    }
                }
            })
            .collect();
        Ok(Self { pdf, pages })
    }

    pub fn page_dims(&self) -> &[PdfPageDim] {
        &self.pages
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Rasterizes one page to RGBA8 bounded by 32 MiB / 4096 px edge / <= 4 px/pt.
    pub fn render_page(&self, page_index: usize, target_width_px: u32) -> Result<PdfRenderedPage, String> {
        let page = self
            .pdf
            .pages()
            .get(page_index)
            .ok_or_else(|| format!("PDF page {} is out of range", page_index + 1))?;
        let (w, h) = page.render_dimensions();
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return Err("PDF page has invalid dimensions".into());
        }
        let w64 = w as f64;
        let h64 = h as f64;
        let desired_scale = if target_width_px > 0 {
            (target_width_px as f64 / w64).clamp(0.01, 4.0)
        } else {
            2.0
        };
        const MAX_PIXELS: f64 = (PDF_MAX_PAGE_RGBA_BYTES / 4) as f64;
        let max_scale = (PDF_MAX_PAGE_EDGE as f64 / w64.max(h64))
            .min(4.0)
            .min((MAX_PIXELS / (w64 * h64)).sqrt());
        let mut scale = desired_scale.min(max_scale);
        if !scale.is_finite() || scale <= 0.0 {
            return Err("PDF page dimensions exceed render limits".into());
        }
        let mut width = (w64 * scale).floor().clamp(1.0, PDF_MAX_PAGE_EDGE as f64) as u32;
        let mut height = (h64 * scale).floor().clamp(1.0, PDF_MAX_PAGE_EDGE as f64) as u32;
        while (width as u64) * (height as u64) * 4 > PDF_MAX_PAGE_RGBA_BYTES as u64 {
            scale *= 0.9;
            width = (w64 * scale).floor().clamp(1.0, PDF_MAX_PAGE_EDGE as f64) as u32;
            height = (h64 * scale).floor().clamp(1.0, PDF_MAX_PAGE_EDGE as f64) as u32;
            if width <= 1 && height <= 1 {
                break;
            }
        }
        let width = width as u16;
        let height = height as u16;

        let pixmap = hayro::render(
            page,
            &RenderCache::new(),
            &interp::InterpreterSettings::default(),
            &RenderSettings {
                x_scale: scale as f32,
                y_scale: scale as f32,
                width: Some(width),
                height: Some(height),
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            },
        );
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for px in pixmap.data() {
            rgba.push(px.r);
            rgba.push(px.g);
            rgba.push(px.b);
            rgba.push(px.a);
        }
        let links = extract_page_links(&self.pdf, page);
        Ok(PdfRenderedPage {
            page_index,
            width: width as u32,
            height: height as u32,
            rgba,
            links,
        })
    }

    pub fn extract_text_page(&self, page_index: usize) -> PdfTextPage {
        match self.pdf.pages().get(page_index) {
            Some(page) => extract_page_text(page),
            None => PdfTextPage::failed(format!("PDF page {} is out of range", page_index + 1)),
        }
    }
}

/// Cross-page text endpoint inside a PDF document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PdfTextAnchor {
    pub page_index: usize,
    pub glyph_index: usize,
}

/// Maximum raw PDF bytes retained across all live open documents in `PdfDocCache`.
const PDF_DOC_CACHE_MAX_BYTES: usize = 128 * 1024 * 1024;
const PDF_DOC_CACHE_MAX_COUNT: usize = 16;
const PDF_DOC_SOURCE_MAX_COUNT: usize = 256;

struct DocSourceInfo {
    path: PathBuf,
    dims: Vec<PdfPageDim>,
    len: u64,
    mtime_secs: i64,
    mtime_nanos: u32,
}

fn stat_source_fingerprint(path: &Path) -> Option<(u64, i64, u32)> {
    let m = std::fs::metadata(path).ok()?;
    let (secs, nanos) = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or((0, 0), |d| (d.as_secs() as i64, d.subsec_nanos()));
    Some((m.len(), secs, nanos))
}

struct DocLru {
    docs: HashMap<u64, (Arc<PdfDoc>, usize)>,
    order: VecDeque<u64>,
    total_bytes: usize,
    /// Path + fingerprint registry for safe transparent reopen if a live doc is evicted.
    sources: HashMap<u64, DocSourceInfo>,
    source_order: VecDeque<u64>,
}

impl DocLru {
    fn new() -> Self {
        Self {
            docs: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            sources: HashMap::new(),
            source_order: VecDeque::new(),
        }
    }

    fn get(&mut self, doc_id: u64) -> Option<Arc<PdfDoc>> {
        let doc = self.docs.get(&doc_id)?.0.clone();
        self.order.retain(|k| *k != doc_id);
        self.order.push_back(doc_id);
        Some(doc)
    }

    fn insert(
        &mut self,
        id: u64,
        doc: Arc<PdfDoc>,
        raw_bytes: usize,
        source_info: Option<DocSourceInfo>,
    ) -> Vec<u64> {
        if let Some((_, old_sz)) = self.docs.remove(&id) {
            self.total_bytes = self.total_bytes.saturating_sub(old_sz);
            self.order.retain(|k| *k != id);
        }
        let mut evicted = Vec::new();
        while self.docs.len() >= PDF_DOC_CACHE_MAX_COUNT
            || (!self.docs.is_empty() && self.total_bytes.saturating_add(raw_bytes) > PDF_DOC_CACHE_MAX_BYTES)
        {
            let Some(old_id) = self.order.pop_front() else {
                break;
            };
            if let Some((_, old_sz)) = self.docs.remove(&old_id) {
                self.total_bytes = self.total_bytes.saturating_sub(old_sz);
                evicted.push(old_id);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(raw_bytes);
        self.docs.insert(id, (doc, raw_bytes));
        self.order.push_back(id);
        if let Some(info) = source_info {
            self.sources.insert(id, info);
            self.source_order.retain(|k| *k != id);
            self.source_order.push_back(id);
            while self.sources.len() > PDF_DOC_SOURCE_MAX_COUNT {
                if let Some(oldest) = self.source_order.pop_front() {
                    self.sources.remove(&oldest);
                }
            }
        }
        evicted
    }

    fn close(&mut self, doc_id: u64) {
        if let Some((_, sz)) = self.docs.remove(&doc_id) {
            self.total_bytes = self.total_bytes.saturating_sub(sz);
        }
        self.order.retain(|k| *k != doc_id);
        self.sources.remove(&doc_id);
        self.source_order.retain(|k| *k != doc_id);
    }
}

/// Thread-safe bounded PDF document (16 docs / 128 MiB raw), bitmap (96 MiB), and text (8 MiB / 64 pages) cache.
pub struct PdfDocCache {
    next_id: AtomicU64,
    docs: Mutex<DocLru>,
    bitmaps: Mutex<BitmapLru>,
    texts: Mutex<TextLru>,
}

struct BitmapLru {
    entries: HashMap<(u64, usize, u32), Arc<PdfRenderedPage>>,
    order: VecDeque<(u64, usize, u32)>,
    total_bytes: usize,
}

impl BitmapLru {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
        }
    }

    fn get(&mut self, key: (u64, usize, u32)) -> Option<Arc<PdfRenderedPage>> {
        let val = self.entries.get(&key)?.clone();
        self.order.retain(|k| *k != key);
        self.order.push_back(key);
        Some(val)
    }

    fn insert(&mut self, key: (u64, usize, u32), page: Arc<PdfRenderedPage>) {
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.byte_size());
            self.order.retain(|k| *k != key);
        }
        let sz = page.byte_size();
        while self.total_bytes + sz > PDF_BITMAP_CACHE_BYTES {
            let Some(evict) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size());
            }
        }
        self.total_bytes += sz;
        self.entries.insert(key, page);
        self.order.push_back(key);
    }

    fn remove_doc(&mut self, doc_id: u64) {
        self.order.retain(|k| k.0 != doc_id);
        self.entries.retain(|k, v| {
            if k.0 == doc_id {
                self.total_bytes = self.total_bytes.saturating_sub(v.byte_size());
                false
            } else {
                true
            }
        });
    }
}

struct TextLru {
    entries: HashMap<(u64, usize), Arc<PdfTextPage>>,
    order: VecDeque<(u64, usize)>,
    total_bytes: usize,
}

impl TextLru {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
        }
    }

    fn get(&mut self, key: (u64, usize)) -> Option<Arc<PdfTextPage>> {
        let val = self.entries.get(&key)?.clone();
        self.order.retain(|k| *k != key);
        self.order.push_back(key);
        Some(val)
    }

    fn insert(&mut self, key: (u64, usize), page: Arc<PdfTextPage>) {
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.byte_size());
            self.order.retain(|k| *k != key);
        }
        let sz = page.byte_size();
        while self.entries.len() >= PDF_TEXT_CACHE_MAX_PAGES
            || self.total_bytes + sz > PDF_TEXT_CACHE_MAX_BYTES
        {
            let Some(evict) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size());
            }
        }
        self.total_bytes += sz;
        self.entries.insert(key, page);
        self.order.push_back(key);
    }

    fn remove_doc(&mut self, doc_id: u64) {
        self.order.retain(|k| k.0 != doc_id);
        self.entries.retain(|k, v| {
            if k.0 == doc_id {
                self.total_bytes = self.total_bytes.saturating_sub(v.byte_size());
                false
            } else {
                true
            }
        });
    }
}

impl PdfDocCache {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            docs: Mutex::new(DocLru::new()),
            bitmaps: Mutex::new(BitmapLru::new()),
            texts: Mutex::new(TextLru::new()),
        }
    }

    /// Opens a PDF document from raw bytes, returning `(doc_id, page_dims)`.
    /// Caps memory by both count (<=16) and raw byte budget (<=128 MiB).
    pub fn open_bytes(&self, bytes: Vec<u8>) -> Result<(u64, Vec<PdfPageDim>), String> {
        self.open_bytes_with_source(bytes, None)
    }

    /// Opens a PDF document recording its backing path so an evicted live card can transparently
    /// re-open its `doc_id` if the user scrolls back to it after opening 17+ PDFs.
    pub fn open_bytes_with_source(
        &self,
        bytes: Vec<u8>,
        source_path: Option<PathBuf>,
    ) -> Result<(u64, Vec<PdfPageDim>), String> {
        let raw_len = bytes.len();
        let doc = Arc::new(PdfDoc::open(bytes)?);
        let dims = doc.page_dims().to_vec();
        let source_info = source_path.and_then(|path| {
            let (len, mtime_secs, mtime_nanos) = stat_source_fingerprint(&path)?;
            Some(DocSourceInfo {
                path,
                dims: dims.clone(),
                len,
                mtime_secs,
                mtime_nanos,
            })
        });
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let evicted_ids = self
            .docs
            .lock()
            .expect("pdf docs lock")
            .insert(id, doc, raw_len, source_info);
        for old_id in evicted_ids {
            self.bitmaps.lock().expect("bitmap lru").remove_doc(old_id);
            self.texts.lock().expect("text lru").remove_doc(old_id);
        }
        Ok((id, dims))
    }

    pub fn close_doc(&self, doc_id: u64) {
        self.docs.lock().expect("pdf docs lock").close(doc_id);
        self.bitmaps.lock().expect("bitmap lru").remove_doc(doc_id);
        self.texts.lock().expect("text lru").remove_doc(doc_id);
    }

    fn get_or_reopen_doc(&self, doc_id: u64) -> Result<Arc<PdfDoc>, String> {
        let reopen_info = {
            let mut g = self.docs.lock().expect("pdf docs lock");
            if let Some(hit) = g.get(doc_id) {
                return Ok(hit);
            }
            g.sources.get(&doc_id).map(|info| {
                (
                    info.path.clone(),
                    info.dims.clone(),
                    info.len,
                    info.mtime_secs,
                    info.mtime_nanos,
                )
            })
        };
        let Some((path, expected_dims, exp_len, exp_secs, exp_nanos)) = reopen_info else {
            return Err("PDF document is no longer loaded".to_string());
        };
        if let Some((cur_len, cur_secs, cur_nanos)) = stat_source_fingerprint(&path)
            && (cur_len != exp_len || cur_secs != exp_secs || cur_nanos != exp_nanos)
        {
            return Err("PDF changed on disk — reload panel".into());
        }
        // Transparently re-open a still-live card whose parsed doc was evicted under LRU pressure.
        let bytes = crate::disk::read_regular_file_bounded(&path, PDF_PREVIEW_MAX_BYTES + 1)?;
        if bytes.len() > PDF_PREVIEW_MAX_BYTES {
            return Err("PDF is too large to preview (64 MB maximum)".into());
        }
        let raw_len = bytes.len();
        let doc = Arc::new(PdfDoc::open(bytes)?);
        if doc.page_dims() != expected_dims.as_slice() {
            return Err("PDF changed on disk — reload panel".into());
        }
        let evicted_ids = self.docs.lock().expect("pdf docs lock").insert(
            doc_id,
            doc.clone(),
            raw_len,
            Some(DocSourceInfo {
                path,
                dims: expected_dims,
                len: exp_len,
                mtime_secs: exp_secs,
                mtime_nanos: exp_nanos,
            }),
        );
        for old_id in evicted_ids {
            if old_id != doc_id {
                self.bitmaps.lock().expect("bitmap lru").remove_doc(old_id);
                self.texts.lock().expect("text lru").remove_doc(old_id);
            }
        }
        Ok(doc)
    }

    /// Bucketed pixel width (quantized to 64px steps) so small resizes hit cache cleanly.
    pub fn bucket_width(width_px: u32) -> u32 {
        let clamped = width_px.clamp(128, PDF_MAX_PAGE_EDGE as u32);
        clamped.div_ceil(64) * 64
    }

    pub fn render_page(
        &self,
        doc_id: u64,
        page_index: usize,
        target_width_px: u32,
    ) -> Result<Arc<PdfRenderedPage>, String> {
        let bucket = Self::bucket_width(target_width_px);
        let key = (doc_id, page_index, bucket);
        if let Some(hit) = self.bitmaps.lock().expect("bitmap lru").get(key) {
            return Ok(hit);
        }
        let doc = self.get_or_reopen_doc(doc_id)?;
        let rendered = Arc::new(doc.render_page(page_index, bucket)?);
        self.bitmaps
            .lock()
            .expect("bitmap lru")
            .insert(key, rendered.clone());
        Ok(rendered)
    }

    pub fn text_page(&self, doc_id: u64, page_index: usize) -> Result<Arc<PdfTextPage>, String> {
        let key = (doc_id, page_index);
        if let Some(hit) = self.texts.lock().expect("text lru").get(key) {
            return Ok(hit);
        }
        let doc = self.get_or_reopen_doc(doc_id)?;
        let extracted = Arc::new(doc.extract_text_page(page_index));
        self.texts
            .lock()
            .expect("text lru")
            .insert(key, extracted.clone());
        Ok(extracted)
    }

    /// Extracts text across `[start..=end]` pages/glyphs, respecting `cancel` and the 8 MiB limit.
    pub fn copy_text_range(
        &self,
        doc_id: u64,
        a: PdfTextAnchor,
        b: PdfTextAnchor,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let doc = self.get_or_reopen_doc(doc_id)?;
        let max_page = doc.page_count().saturating_sub(1);
        let first_p = start.page_index.min(max_page);
        let last_p = end.page_index.min(max_page);
        let mut out = String::new();
        for p in first_p..=last_p {
            if cancel.load(Ordering::Relaxed) {
                return Err("PDF copy cancelled".into());
            }
            let tp = self.text_page(doc_id, p)?;
            if let Some(err) = &tp.error {
                return Err(err.clone());
            }
            let chunk = if tp.glyphs.is_empty() {
                ""
            } else if first_p == last_p {
                tp.slice_glyphs(start.glyph_index, end.glyph_index)
            } else if p == first_p {
                tp.slice_glyphs(start.glyph_index, tp.glyphs.len() - 1)
            } else if p == last_p {
                tp.slice_glyphs(0, end.glyph_index)
            } else {
                tp.text.as_str()
            };
            if !out.is_empty() && !chunk.is_empty() {
                out.push('\n');
            }
            if out.len() + chunk.len() > PDF_COPY_MAX_BYTES {
                return Err("Selection exceeds 8 MB copy limit".into());
            }
            out.push_str(chunk);
        }
        Ok(out)
    }

    /// Extracts paginated plain text from a PDF (used as agent fallback for 15–64 MiB PDFs).
    pub fn extract_all_text_paginated(
        bytes: Vec<u8>,
        byte_offset: usize,
        max_bytes: usize,
    ) -> Result<(String, usize, bool, usize), String> {
        let doc = PdfDoc::open(bytes)?;
        let total_pages = doc.page_count();
        let mut full = String::new();
        for i in 0..total_pages {
            let page = doc.extract_text_page(i);
            if !page.text.is_empty() {
                if !full.is_empty() {
                    full.push_str("\n\n");
                }
                full.push_str(&format!("--- Page {} ---\n", i + 1));
                full.push_str(&page.text);
            }
            if full.len() > byte_offset.saturating_add(max_bytes).saturating_add(64 * 1024) {
                break;
            }
        }
        let start = clamp_utf8_boundary(&full, byte_offset.min(full.len()));
        let end = clamp_utf8_boundary(&full, (start + max_bytes).min(full.len()));
        let truncated = end < full.len();
        Ok((full[start..end].to_string(), end, truncated, total_pages))
    }
}

impl Default for PdfDocCache {
    fn default() -> Self {
        Self::new()
    }
}

fn clamp_utf8_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

// ---------------------------------------------------------------------------
// Text extraction via hayro_interpret::Device
// ---------------------------------------------------------------------------

fn extract_page_text(page: &Page<'_>) -> PdfTextPage {
    let (w, h) = page.render_dimensions();
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return PdfTextPage::default();
    }
    let mut device = TextDevice {
        page: PdfTextPage::default(),
        size: (w as f64, h as f64),
        previous: None,
    };
    let cache = interp::InterpreterCache::new();
    let mut context = interp::Context::new(
        page.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, w as f64, h as f64),
        &cache,
        page.xref(),
        interp::InterpreterSettings::default(),
    );
    interp::interpret_page(page, &mut context, &mut device);
    device.page
}

struct TextDevice {
    page: PdfTextPage,
    size: (f64, f64),
    previous: Option<(Point, Affine, String)>,
}

impl<'a> interp::Device<'a> for TextDevice {
    fn draw_glyph(
        &mut self,
        glyph: &Glyph<'a>,
        transform: Affine,
        glyph_transform: Affine,
        _: &interp::Paint<'a>,
        _: &interp::GlyphDrawMode,
    ) {
        if self.page.error.is_some() {
            return;
        }
        let text = match glyph.as_unicode() {
            Some(BfString::Char(c)) => c.to_string(),
            Some(BfString::String(s)) => s,
            None => return,
        };
        if text.is_empty() || text.chars().any(char::is_control) {
            return;
        }
        let affine = transform * glyph_transform;
        if !affine.as_coeffs().iter().all(|v| v.is_finite()) || affine.determinant().abs() < 1e-12 {
            return;
        }
        let (width, bottom, top) = match glyph {
            Glyph::Outline(g) => {
                let b = g.outline().bounding_box();
                (
                    g.advance_width().map(f64::from).unwrap_or(b.x1).max(1.0),
                    b.y0.min(-200.0),
                    b.y1.max(800.0),
                )
            }
            Glyph::Type3(_) => (500.0, -200.0, 800.0),
        };
        let quad = [(0.0, top), (width, top), (width, bottom), (0.0, bottom)].map(|p| {
            let p = affine * Point::from(p);
            [p.x / self.size.0, p.y / self.size.1]
        });
        if (0..2).any(|axis| {
            quad.iter().all(|p| p[axis] < 0.0) || quad.iter().all(|p| p[axis] > 1.0)
        }) {
            return;
        }
        let mut sep = "";
        if let Some((end, prev_aff, prev_val)) = &self.previous {
            // Skip duplicate fill-and-stroke glyph emission.
            if *prev_aff == affine && *prev_val == text {
                return;
            }
            let delta = affine.inverse() * *end;
            if delta.y.abs() > 650.0 || delta.x > width + 500.0 {
                sep = "\n";
            } else if delta.x < -150.0
                && !self.page.text.ends_with(char::is_whitespace)
                && !text.starts_with(char::is_whitespace)
            {
                sep = " ";
            }
        }
        if !self.page.push(&text, sep, quad) {
            self.page = PdfTextPage::failed(
                "This page has too much text to select; open it with the system viewer".into(),
            );
            self.previous = None;
            return;
        }
        self.previous = Some((affine * Point::new(width, 0.0), affine, text));
    }

    fn set_soft_mask(&mut self, _: Option<interp::SoftMask<'a>>) {}
    fn set_blend_mode(&mut self, _: interp::BlendMode) {}
    fn draw_path(&mut self, _: &BezPath, _: Affine, _: &interp::Paint<'a>, _: &interp::PathDrawMode) {}
    fn push_clip_path(&mut self, _: &interp::ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<interp::SoftMask<'a>>,
        _: interp::BlendMode,
    ) {
    }
    fn draw_image(&mut self, _: interp::Image<'a, '_>, _: Affine) {}
    fn pop_clip_path(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

// ---------------------------------------------------------------------------
// Link annotation extraction (HTTP/HTTPS/mailto + internal page / named dest)
// ---------------------------------------------------------------------------

fn extract_page_links(pdf: &Pdf, page: &Page<'_>) -> Vec<PdfLinkBox> {
    let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") else {
        return Vec::new();
    };
    let root = pdf
        .xref()
        .get::<Dict<'_>>(pdf.xref().root_id())
        .unwrap_or_default();
    let mut dest_index = PdfDestIndex::new(pdf);
    annots
        .iter::<Dict<'_>>()
        .take(4096)
        .filter_map(|annot| {
            if annot.get::<Name<'_>>(b"Subtype").as_deref() != Some(b"Link") {
                return None;
            }
            // Skip Invisible (1), Hidden (2), NoView (32).
            if annot.get::<i32>(b"F").unwrap_or(0) & 35 != 0 {
                return None;
            }
            let rect = transform_link_rect(page, annot.get::<PdfRect>(b"Rect")?)?;
            let target = if let Some(dest) = annot.get::<Object<'_>>(b"Dest") {
                dest_index.resolve_dest(pdf, &root, dest, 0).map(PdfLinkTarget::Page)
            } else {
                let action = annot.get::<Dict<'_>>(b"A")?;
                match action.get::<Name<'_>>(b"S").as_deref()? {
                    b"URI" => {
                        let raw_uri = pdf_string_to_utf8(&action.get::<PdfString<'_>>(b"URI")?);
                        let base = root
                            .get::<Dict<'_>>(b"URI")
                            .and_then(|d| d.get::<PdfString<'_>>(b"Base"))
                            .map(|s| pdf_string_to_utf8(&s));
                        sanitize_external_uri(&raw_uri, base.as_deref()).map(PdfLinkTarget::Url)
                    }
                    b"GoTo" => dest_index
                        .resolve_dest(pdf, &root, action.get::<Object<'_>>(b"D")?, 0)
                        .map(PdfLinkTarget::Page),
                    // Strictly ignore Launch / JavaScript / GoToR / GoToE / file actions.
                    _ => None,
                }
            }?;
            Some(PdfLinkBox {
                left_bp: (rect[0] * 10_000.0).round().clamp(0.0, 10_000.0) as u16,
                top_bp: (rect[1] * 10_000.0).round().clamp(0.0, 10_000.0) as u16,
                right_bp: (rect[2] * 10_000.0).round().clamp(0.0, 10_000.0) as u16,
                bottom_bp: (rect[3] * 10_000.0).round().clamp(0.0, 10_000.0) as u16,
                target,
            })
        })
        .collect()
}

fn transform_link_rect(page: &Page<'_>, r: PdfRect) -> Option<[f64; 4]> {
    let [a, b, c, d, e, f] = page.initial_transform(true).as_coeffs();
    let (w, h) = page.render_dimensions();
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut out = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for (x, y) in [(r.x0, r.y0), (r.x1, r.y0), (r.x0, r.y1), (r.x1, r.y1)] {
        let nx = (a * x + c * y + e) / w as f64;
        let ny = (b * x + d * y + f) / h as f64;
        if !nx.is_finite() || !ny.is_finite() {
            return None;
        }
        out[0] = out[0].min(nx);
        out[1] = out[1].min(ny);
        out[2] = out[2].max(nx);
        out[3] = out[3].max(ny);
    }
    let out = out.map(|v| v.clamp(0.0, 1.0));
    (out[2] > out[0] && out[3] > out[1]).then_some(out)
}

fn pdf_string_to_utf8(s: &PdfString<'_>) -> String {
    let bytes: &[u8] = s;
    if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 2 {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn sanitize_external_uri(raw: &str, base: Option<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:") {
        return Some(trimmed.to_string());
    }
    if let Some(b) = base {
        let b_trimmed = b.trim();
        let b_lc = b_trimmed.to_ascii_lowercase();
        if (b_lc.starts_with("http://") || b_lc.starts_with("https://")) && !trimmed.contains(':') {
            let joined = if b_trimmed.ends_with('/') || trimmed.starts_with('/') {
                format!("{b_trimmed}{trimmed}")
            } else {
                format!("{b_trimmed}/{trimmed}")
            };
            return Some(joined);
        }
    }
    None
}

/// Per-page O(1) lookup index for PDF page ObjRefs and bounded named destinations (prevents
/// hostile PDFs with 4096 links × 512 name-tree nodes from pinning the render worker).
struct PdfDestIndex {
    page_refs: HashMap<i32, usize>,
    named_dests: Option<HashMap<Vec<u8>, usize>>,
}

impl PdfDestIndex {
    fn new(pdf: &Pdf) -> Self {
        let mut page_refs = HashMap::with_capacity(pdf.pages().len());
        for (idx, page) in pdf.pages().iter().enumerate() {
            if let Some(id) = page.raw().obj_id() {
                page_refs.insert(id.obj_number, idx);
            }
        }
        Self {
            page_refs,
            named_dests: None,
        }
    }

    fn resolve_explicit_dest(&self, pdf: &Pdf, dest: Object<'_>, depth: u8) -> Option<usize> {
        if depth > 4 {
            return None;
        }
        match dest {
            Object::Array(arr) => {
                if let Some(page_ref) = arr.raw_iter().next().and_then(|o| o.as_obj_ref()) {
                    return self.page_refs.get(&page_ref.obj_number).copied();
                }
                if let Some(idx) = arr.iter::<i32>().next()
                    && idx >= 0
                    && (idx as usize) < pdf.pages().len()
                {
                    return Some(idx as usize);
                }
                None
            }
            Object::Dict(d) => {
                let inner = d.get::<Object<'_>>(b"D")?;
                self.resolve_explicit_dest(pdf, inner, depth + 1)
            }
            _ => None,
        }
    }

    fn ensure_named_dests(&mut self, pdf: &Pdf, root: &Dict<'_>) {
        if self.named_dests.is_some() {
            return;
        }
        let mut map: HashMap<Vec<u8>, usize> = HashMap::new();
        if let Some(names) = root.get::<Dict<'_>>(b"Names")
            && let Some(dest_tree) = names.get::<Dict<'_>>(b"Dests")
        {
            let mut visited: HashSet<i32> = HashSet::new();
            let mut node_budget: usize = 512;
            let mut entry_budget: usize = 8192;
            collect_name_tree(
                self,
                pdf,
                &dest_tree,
                0,
                &mut visited,
                &mut node_budget,
                &mut entry_budget,
                &mut map,
            );
        }
        self.named_dests = Some(map);
    }

    fn resolve_dest(&mut self, pdf: &Pdf, root: &Dict<'_>, dest: Object<'_>, depth: u8) -> Option<usize> {
        if depth > 6 {
            return None;
        }
        match dest {
            Object::Array(_) | Object::Dict(_) => self.resolve_explicit_dest(pdf, dest, depth),
            Object::Name(name) => self.lookup_named_dest(pdf, root, name.as_ref(), depth + 1),
            Object::String(s) => {
                let key: &[u8] = &s;
                self.lookup_named_dest(pdf, root, key, depth + 1)
            }
            _ => None,
        }
    }

    fn lookup_named_dest(
        &mut self,
        pdf: &Pdf,
        root: &Dict<'_>,
        key: &[u8],
        depth: u8,
    ) -> Option<usize> {
        if let Some(dests) = root.get::<Dict<'_>>(b"Dests")
            && let Some(obj) = dests.get::<Object<'_>>(key)
        {
            return self.resolve_explicit_dest(pdf, obj, depth);
        }
        self.ensure_named_dests(pdf, root);
        self.named_dests.as_ref().and_then(|m| m.get(key).copied())
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_name_tree<'a>(
    index: &PdfDestIndex,
    pdf: &Pdf,
    node: &Dict<'a>,
    depth: u8,
    visited: &mut HashSet<i32>,
    node_budget: &mut usize,
    entry_budget: &mut usize,
    out: &mut HashMap<Vec<u8>, usize>,
) {
    if depth > 16 || *node_budget == 0 || *entry_budget == 0 {
        return;
    }
    *node_budget -= 1;
    if let Some(oid) = node.obj_id()
        && !visited.insert(oid.obj_number)
    {
        return;
    }
    if let Some(names) = node.get::<Array<'a>>(b"Names") {
        let mut iter = names.iter::<Object<'a>>();
        while *entry_budget > 0 {
            let (Some(k_obj), Some(v_obj)) = (iter.next(), iter.next()) else {
                break;
            };
            *entry_budget -= 1;
            if let Object::String(s) = k_obj {
                let k_bytes: &[u8] = &s;
                if let Some(page_idx) = index.resolve_explicit_dest(pdf, v_obj, 0) {
                    out.entry(k_bytes.to_vec()).or_insert(page_idx);
                }
            }
        }
    }
    if let Some(kids) = node.get::<Array<'a>>(b"Kids") {
        for kid in kids.iter::<Dict<'a>>().take(256) {
            if *node_budget == 0 || *entry_budget == 0 {
                return;
            }
            collect_name_tree(
                index,
                pdf,
                &kid,
                depth + 1,
                visited,
                node_budget,
                entry_budget,
                out,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample_two_page_pdf() -> Vec<u8> {
        use std::fmt::Write;
        let page1_stream = "BT /F1 18 Tf 50 700 Td (Superapp PDF Test) Tj 0 -30 Td (https://example.com) Tj ET";
        let page2_stream = "BT /F1 18 Tf 50 520 Td (Second Page Content) Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 6 0 R /Annots [8 0 R 9 0 R] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 792 612] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
            format!("<< /Length {} >>\nstream\n{page1_stream}\nendstream", page1_stream.len()),
            format!("<< /Length {} >>\nstream\n{page2_stream}\nendstream", page2_stream.len()),
            "<< /Type /Annot /Subtype /Link /Rect [50 660 250 690] /A << /S /URI /URI (https://example.com) >> >>".to_string(),
            "<< /Type /Annot /Subtype /Link /Rect [50 620 250 650] /A << /S /Launch /F (evil.sh) >> >>".to_string(),
        ];
        let mut out = "%PDF-1.4\n".to_string();
        let mut offsets = Vec::new();
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(out.len());
            writeln!(out, "{} 0 obj\n{obj}\nendobj", i + 1).unwrap();
        }
        let xref = out.len();
        writeln!(out, "xref\n0 {}", objects.len() + 1).unwrap();
        writeln!(out, "0000000000 65535 f ").unwrap();
        for off in offsets {
            writeln!(out, "{off:010} 00000 n ").unwrap();
        }
        write!(
            out,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .unwrap();
        out.into_bytes()
    }

    #[test]
    fn pdf_cache_renders_extracts_text_and_filters_unsafe_links() {
        let cache = PdfDocCache::new();
        let (doc_id, dims) = cache.open_bytes(sample_two_page_pdf()).expect("open pdf");
        assert_eq!(dims.len(), 2);
        assert_eq!((dims[0].width_pt, dims[0].height_pt), (612, 792));
        assert_eq!((dims[1].width_pt, dims[1].height_pt), (792, 612));

        let page0 = cache.render_page(doc_id, 0, 400).expect("render page 0");
        assert!(page0.width > 0 && page0.height > 0);
        assert_eq!(page0.rgba.len(), page0.width as usize * page0.height as usize * 4);
        // Only the safe https:// link survives; /Launch evil.sh is dropped!
        assert_eq!(page0.links.len(), 1);
        assert_eq!(
            page0.links[0].target,
            PdfLinkTarget::Url("https://example.com".into())
        );

        let text0 = cache.text_page(doc_id, 0).expect("extract text 0");
        assert!(text0.text.contains("Superapp PDF Test"));
        let copied = cache
            .copy_text_range(
                doc_id,
                PdfTextAnchor { page_index: 0, glyph_index: 0 },
                PdfTextAnchor { page_index: 1, glyph_index: 5 },
                &AtomicBool::new(false),
            )
            .expect("cross-page copy");
        assert!(copied.contains("Superapp PDF Test"));
        assert!(copied.contains("Second"));

        cache.close_doc(doc_id);
        assert!(cache.render_page(doc_id, 0, 400).is_err());
    }

    #[test]
    fn giant_pdf_page_never_exceeds_32mib_and_cyclic_name_tree_terminates() {
        use std::fmt::Write;
        // Giant 20,000pt x 20,000pt page + cyclic /Names /Dests /Kids self-reference!
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R /Names << /Dests 5 0 R >> >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20000 20000] /Annots [4 0 R] >>".to_string(),
            "<< /Type /Annot /Subtype /Link /Rect [0 0 100 100] /Dest (missing_cyclic_dest) >>".to_string(),
            "<< /Kids [5 0 R 5 0 R] >>".to_string(),
        ];
        let mut out = "%PDF-1.4\n".to_string();
        let mut offsets = Vec::new();
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(out.len());
            writeln!(out, "{} 0 obj\n{obj}\nendobj", i + 1).unwrap();
        }
        let xref = out.len();
        writeln!(out, "xref\n0 {}", objects.len() + 1).unwrap();
        writeln!(out, "0000000000 65535 f ").unwrap();
        for off in offsets {
            writeln!(out, "{off:010} 00000 n ").unwrap();
        }
        write!(
            out,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .unwrap();

        let cache = PdfDocCache::new();
        let (doc_id, dims) = cache.open_bytes(out.into_bytes()).expect("open giant cyclic pdf");
        assert_eq!(dims.len(), 1);
        let page = cache.render_page(doc_id, 0, 2048).expect("render giant page");
        assert!(
            page.rgba.len() <= PDF_MAX_PAGE_RGBA_BYTES,
            "giant PDF bitmap {} bytes exceeded 32 MiB cap!",
            page.rgba.len()
        );
        assert!(page.links.is_empty(), "cyclic missing dest must terminate safely");
    }

    #[test]
    fn evicted_live_pdf_transparently_reopens_after_17th_doc() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pdf_path = tmp.path().join("doc0.pdf");
        let sample = sample_two_page_pdf();
        std::fs::write(&pdf_path, &sample).unwrap();

        let cache = PdfDocCache::new();
        let (first_id, _) = cache
            .open_bytes_with_source(sample.clone(), Some(pdf_path))
            .expect("open doc 0");
        for _ in 0..17 {
            cache.open_bytes(sample.clone()).expect("open extra doc");
        }
        let page = cache
            .render_page(first_id, 0, 512)
            .expect("evicted live doc must reopen transparently");
        assert!(page.width > 0 && page.height > 0);
    }
}
