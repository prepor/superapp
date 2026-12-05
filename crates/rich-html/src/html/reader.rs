//! Omamail-inspired Reader View builder: transforms a bounded HTML DOM into a
//! pure-monochrome semantic `RichDoc` with inferred headings, unwrapped layout
//! tables, preserved data tables, picture grids, quote collapsing, and image refs.

use std::collections::HashMap;

use superapp_core::ui::{Align, DocBlock, DocMode, InlineSpan, MediaKind, RichDoc};

use super::policy::{
    ImageSrcKind, background_of, border_color_of, classify_image_src_with_base, declarations,
    is_bold_weight, is_hidden, is_tracking_pixel, normalize_cid, parse_css_color, parse_image_dim,
    parse_px_clamped, re, readable_on, resolve_image_dims, sanitize_href_with_base,
    sanitize_media_url, source_space, split_bare_urls, style_prop, undrawn, url_hash,
};
use super::tree::{MAX_DEPTH, Node};

/// Resolved image lookup passed during HTML -> `RichDoc` projection.
#[derive(Clone, Debug, Default)]
pub struct ImageResolver {
    /// Map of normalized `cid` (lowercase, no `<>`) -> local file path.
    pub cid_paths: HashMap<String, String>,
    /// Map of remote `url_hash` -> `(local_path, width, height)`.
    pub remote_cache: HashMap<String, (String, u16, u16)>,
}

/// Output of HTML parsing for a single mode: the rendered `RichDoc` plus discovered remote image URLs.
#[derive(Clone, Debug)]
pub struct PreparedDoc {
    pub doc: RichDoc,
    pub remote_image_urls: Vec<String>,
    pub inline_data_uris: Vec<(String, String)>,
}

#[derive(Clone, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
}

/// Options controlling HTML -> `RichDoc` projection (used by Mail and RSS).
#[derive(Clone, Debug, Default)]
pub struct HtmlOptions {
    /// Optional `http://` or `https://` base URL for resolving relative links, images, and media.
    pub base_url: Option<String>,
    /// When `true`, `<video>` and `<audio>` elements emit `DocBlock::Media` blocks (used by RSS).
    pub allow_media: bool,
}

pub(crate) struct ReaderCtx<'a> {
    pub resolver: &'a ImageResolver,
    pub base_url: Option<String>,
    pub allow_media: bool,
    pub remote_urls: Vec<String>,
    pub inline_data_uris: Vec<(String, String)>,
    pub max_images: usize,
    pub image_count: usize,
    pub max_media: usize,
    pub media_count: usize,
    pub next_quote_id: usize,
}

impl<'a> ReaderCtx<'a> {
    pub fn new_with_options(resolver: &'a ImageResolver, opts: &HtmlOptions) -> Self {
        Self {
            resolver,
            base_url: opts.base_url.clone(),
            allow_media: opts.allow_media,
            remote_urls: Vec::new(),
            inline_data_uris: Vec::new(),
            max_images: 64,
            image_count: 0,
            max_media: 16,
            media_count: 0,
            next_quote_id: 1,
        }
    }

    pub fn alloc_quote_id(&mut self) -> String {
        let id = format!("q-{}", self.next_quote_id);
        self.next_quote_id += 1;
        id
    }

    pub fn record_remote_url(&mut self, url: &str) {
        if self.remote_urls.len() < self.max_images && !self.remote_urls.iter().any(|u| u == url) {
            self.remote_urls.push(url.to_string());
        }
    }
}

#[derive(Default)]
struct BlockBuilder {
    blocks: Vec<DocBlock>,
    spans: Vec<InlineSpan>,
    pending_space: bool,
    has_content: bool,
}

impl BlockBuilder {
    fn emit_space_if_needed(&mut self, style: &InlineStyle) {
        if !self.pending_space || !self.has_content {
            return;
        }
        self.pending_space = false;
        // Keep inter-word space outside link underlines so links never start with an underlined space.
        if let Some(InlineSpan::Text { text, link: None, .. }) = self.spans.last_mut() {
            text.push(' ');
            return;
        }
        self.spans.push(InlineSpan::Text {
            text: " ".into(),
            bold: style.bold,
            italic: style.italic,
            underline: false,
            strike: false,
            code: style.code,
            color: None,
            link: None,
        });
    }

    fn push_text(&mut self, raw: &str, style: &InlineStyle) {
        let cleaned = source_space(&undrawn(raw));
        if cleaned.is_empty() {
            return;
        }
        let core = cleaned.trim_matches(' ');
        if core.is_empty() {
            if self.has_content {
                self.pending_space = true;
            }
            return;
        }
        if cleaned.starts_with(' ')
            && self.has_content
            && !matches!(self.spans.last(), Some(InlineSpan::LineBreak))
        {
            self.pending_space = true;
        }
        let ends_space = cleaned.ends_with(' ');

        if style.link.is_some() || style.code {
            self.emit_space_if_needed(style);
            self.append_run(core, style, style.link.clone());
        } else {
            let pieces = split_bare_urls(core);
            for (idx, (segment, href)) in pieces.into_iter().enumerate() {
                if idx == 0 {
                    self.emit_space_if_needed(style);
                }
                if !segment.is_empty() {
                    self.append_run(&segment, style, href);
                }
            }
        }
        self.has_content = true;
        self.pending_space = ends_space;
    }

    fn append_run(&mut self, text: &str, style: &InlineStyle, link: Option<String>) {
        if let Some(InlineSpan::Text {
            text: prev,
            bold,
            italic,
            underline,
            strike,
            code,
            color,
            link: prev_link,
        }) = self.spans.last_mut()
            && *bold == style.bold
            && *italic == style.italic
            && *underline == style.underline
            && *strike == style.strike
            && *code == style.code
            && color.is_none()
            && *prev_link == link
        {
            prev.push_str(text);
            return;
        }
        self.spans.push(InlineSpan::Text {
            text: text.to_string(),
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            strike: style.strike,
            code: style.code,
            color: None,
            link,
        });
    }

    fn push_br(&mut self) {
        if !self.has_content {
            return;
        }
        if matches!(self.spans.last(), Some(InlineSpan::LineBreak)) {
            return;
        }
        self.spans.push(InlineSpan::LineBreak);
        self.pending_space = false;
    }

    fn push_inline_image(&mut self, span: InlineSpan, style: &InlineStyle) {
        self.emit_space_if_needed(style);
        self.spans.push(span);
        self.has_content = true;
        self.pending_space = false;
    }

    fn flush_paragraph(&mut self) {
        let mut spans = std::mem::take(&mut self.spans);
        self.pending_space = false;
        self.has_content = false;
        trim_spans(&mut spans);
        if spans_meaningful(&spans) {
            self.blocks.push(DocBlock::Paragraph {
                align: Align::Left,
                truncate: false,
                spans,
            });
        }
    }
}

pub(crate) fn trim_spans(spans: &mut Vec<InlineSpan>) {
    let is_blank = |s: &InlineSpan| match s {
        InlineSpan::LineBreak => true,
        InlineSpan::Text { text, .. } | InlineSpan::Badge { text, .. } => text.trim().is_empty(),
        InlineSpan::InlineImage { .. } | InlineSpan::Swatch { .. } => false,
    };
    while spans.first().is_some_and(is_blank) {
        spans.remove(0);
    }
    while spans.last().is_some_and(is_blank) {
        spans.pop();
    }
}

pub(crate) fn spans_meaningful(spans: &[InlineSpan]) -> bool {
    spans.iter().any(|s| match s {
        InlineSpan::Text { text, .. } | InlineSpan::Badge { text, .. } => !text.trim().is_empty(),
        InlineSpan::InlineImage { .. } | InlineSpan::Swatch { .. } => true,
        InlineSpan::LineBreak => false,
    })
}

pub(crate) fn spans_char_len(spans: &[InlineSpan]) -> usize {
    spans
        .iter()
        .map(|s| match s {
            InlineSpan::Text { text, .. } | InlineSpan::Badge { text, .. } => text.chars().count(),
            InlineSpan::InlineImage { .. } => 8,
            InlineSpan::Swatch { .. } => 2,
            InlineSpan::LineBreak => 1,
        })
        .sum()
}

pub(crate) fn is_dropped_reader(name: &str) -> bool {
    matches!(
        name,
        "script"
            | "style"
            | "iframe"
            | "object"
            | "embed"
            | "applet"
            | "noscript"
            | "meta"
            | "link"
            | "base"
            | "title"
            | "textarea"
            | "head"
            | "input"
            | "select"
            | "option"
            | "optgroup"
            | "svg"
            | "canvas"
            | "map"
            | "area"
            | "frame"
            | "frameset"
            | "video"
            | "audio"
            | "source"
            | "track"
            | "param"
            | "template"
            | "col"
            | "colgroup"
            | "button"
    )
}

pub(crate) fn is_table_part(name: &str) -> bool {
    matches!(
        name,
        "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th"
    )
}

pub(crate) fn collect_own_rows<'a>(table: &'a Node, out: &mut Vec<&'a Node>) {
    for c in &table.children {
        if !c.is_element() || c.name == "table" {
            continue;
        }
        if c.name == "tr" {
            out.push(c);
        } else if matches!(c.name.as_str(), "thead" | "tbody" | "tfoot") {
            collect_own_rows(c, out);
        }
    }
}

pub(crate) fn is_grid_table(table: &Node) -> bool {
    let mut rows = Vec::new();
    collect_own_rows(table, &mut rows);
    rows.iter()
        .filter(|r| {
            r.children
                .iter()
                .filter(|c| c.is_element() && matches!(c.name.as_str(), "td" | "th"))
                .count()
                >= 2
        })
        .count()
        >= 2
}

pub(crate) fn is_quote_container(node: &Node) -> bool {
    if node.name == "blockquote" {
        return true;
    }
    let class = node.attr("class").to_ascii_lowercase();
    let id = node.attr("id").to_ascii_lowercase();
    if class.split_whitespace().any(|c| {
        matches!(
            c,
            "gmail_quote" | "gmail_extra" | "yahoo_quoted" | "moz-cite-prefix"
        )
    }) {
        return true;
    }
    if matches!(
        id.as_str(),
        "divrplyfwdmsg" | "appendonsend" | "mail-editor-reference-message-container"
    ) {
        return true;
    }
    false
}

pub(crate) fn inferred_heading_level(styles: &[(String, String)]) -> Option<u8> {
    let size = style_prop(styles, "font-size")?;
    let v = size.trim().to_ascii_lowercase();
    let v = v.strip_suffix("!important").unwrap_or(&v).trim();
    let num = re!(r"^[+-]?(?:\d+(?:\.\d*)?|\.\d+)")
        .find(v)
        .and_then(|m| m.as_str().parse::<f64>().ok())?;
    let px = if v.ends_with("px") {
        num
    } else if v.ends_with("pt") {
        num * 4.0 / 3.0
    } else if v.ends_with("em") || v.ends_with("rem") {
        num * 16.0
    } else if v.ends_with('%') {
        num * 0.16
    } else {
        0.0
    };
    if px >= 26.0 {
        Some(2)
    } else if px >= 20.0 || (px >= 17.5 && is_bold_weight(styles, 500)) {
        Some(3)
    } else {
        None
    }
}

pub(crate) fn align_of_node(node: &Node, styles: &[(String, String)]) -> Option<Align> {
    if node.name == "center" {
        return Some(Align::Center);
    }
    let raw = style_prop(styles, "text-align")
        .or_else(|| {
            let a = node.attr("align");
            (!a.is_empty()).then_some(a)
        })?
        .trim()
        .to_ascii_lowercase();
    let raw = raw.strip_suffix("!important").unwrap_or(&raw).trim();
    match raw {
        "center" | "middle" | "-webkit-center" => Some(Align::Center),
        "right" | "end" => Some(Align::Right),
        "left" | "start" | "initial" => Some(Align::Left),
        _ => None,
    }
}

pub(crate) fn has_visible_image(node: &Node, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    for c in &node.children {
        if !c.is_element() || is_dropped_reader(&c.name) {
            continue;
        }
        let st = declarations(c.attr("style"));
        if is_hidden(c, &st) {
            continue;
        }
        if c.name == "img" && !is_tracking_pixel(c) {
            return true;
        }
        if has_visible_image(c, depth + 1) {
            return true;
        }
    }
    false
}

fn contains_image(nodes: &[Node]) -> bool {
    nodes.iter().any(|n| {
        if !n.is_element() || is_dropped_reader(&n.name) {
            return false;
        }
        let st = declarations(n.attr("style"));
        if is_hidden(n, &st) {
            return false;
        }
        (n.name == "img" && !is_tracking_pixel(n)) || contains_image(&n.children)
    })
}

pub(crate) fn is_furniture_cell(node: &Node) -> bool {
    let st = declarations(node.attr("style"));
    if is_hidden(node, &st) {
        return true;
    }
    !contains_image(&node.children)
        && re!(r"^[\s\u{00a0}\u{2007}\u{200a}\u{034f}]*[|\u{00b7}\u{2022}\u{2013}\u{2014}/-]?[\s\u{00a0}\u{2007}\u{200a}\u{034f}]*$")
            .is_match(&node.plain_text_concat())
}

fn has_column_semantics(cell: &Node) -> bool {
    let cls = cell.attr("class").to_ascii_lowercase();
    if cls
        .split_whitespace()
        .any(|c| c == "column" || c.starts_with("column-") || c.starts_with("col-") || c == "col")
    {
        return true;
    }
    let w_attr = cell.attr("width").trim();
    if w_attr.ends_with('%') && w_attr != "100%" {
        return true;
    }
    let st = declarations(cell.attr("style"));
    if let Some(w_css) = style_prop(&st, "width") {
        let lw = w_css.trim().to_ascii_lowercase();
        if lw.ends_with('%') && lw != "100%" {
            return true;
        }
    }
    false
}

/// Returns true when a cell contains ONLY a compact icon/logo/thumbnail image (`<= 160px`) and no prose.
pub(crate) fn is_small_icon_cell(cell: &Node) -> bool {
    let txt = source_space(&undrawn(&cell.plain_text_concat()));
    if !txt.trim().is_empty() {
        return false;
    }
    fn find_sole_small_img(node: &Node, depth: usize, found: &mut Option<bool>) -> bool {
        if depth > 8 {
            return false;
        }
        for c in &node.children {
            if !c.is_element() || is_dropped_reader(&c.name) {
                continue;
            }
            let st = declarations(c.attr("style"));
            if is_hidden(c, &st) {
                continue;
            }
            if c.name == "img" {
                if is_tracking_pixel(c) {
                    continue;
                }
                if found.is_some() {
                    return false;
                }
                let w = parse_image_dim(c, "width", 1600);
                let h = parse_image_dim(c, "height", 1600);
                let ok = match (w, h) {
                    (Some(wv), Some(hv)) => wv <= 180 && hv <= 160,
                    (Some(wv), None) => wv <= 180,
                    (None, Some(hv)) => hv <= 120,
                    (None, None) => false,
                };
                *found = Some(ok);
            } else if !find_sole_small_img(c, depth + 1, found) {
                return false;
            }
        }
        true
    }
    let mut found = None;
    find_sole_small_img(cell, 0, &mut found) && found == Some(true)
}

/// Detects whether a `<tr>` is a clean horizontal multi-column layout row:
/// 1. Media/transaction/navbar row (`[icon/logo] [details/nav] [optional right value]`)
/// 2. 2-column key-value summary row (`Total` left | `€13.95` right)
/// 3. 2–4 column step/status/nav bar (`role="listitem"` or `width="25%"`, e.g. Amazon shipment tracker)
/// 4. 2–3 column product/story card grid (e.g. KoRo/BeeFree/Braze `width="50%"` cards)
pub(crate) fn is_semantic_columns_row(row: &Node) -> bool {
    if row.name != "tr" {
        return false;
    }
    let cells: Vec<&Node> = row
        .children
        .iter()
        .filter(|c| {
            c.is_element() && matches!(c.name.as_str(), "td" | "th") && !is_furniture_cell(c)
        })
        .collect();
    if !(2..=4).contains(&cells.len()) {
        return false;
    }
    let text_lens: Vec<usize> = cells
        .iter()
        .map(|c| source_space(&undrawn(&c.plain_text_concat())).trim().chars().count())
        .collect();
    let total_text: usize = text_lens.iter().sum();

    // Case 1: Compact media/item/transaction/navbar row (`[icon/logo, text/links, optional price]`).
    if cells.len() <= 3 {
        let has_icon_col = cells.iter().any(|c| is_small_icon_cell(c));
        if has_icon_col && total_text > 0 && total_text <= 280 {
            return true;
        }
    }

    // Case 2: 2-column key-value summary / heading+legend row (`Total` | right-aligned `€13.95`).
    if cells.len() == 2 && text_lens[0] > 0 && text_lens[0] <= 80 && text_lens[1] > 0 && text_lens[1] <= 80 {
        let r_st = declarations(cells[1].attr("style"));
        let right_aligned = align_of_node(cells[1], &r_st) == Some(Align::Right);
        if right_aligned && !has_visible_image(cells[0], 0) && !has_visible_image(cells[1], 0) {
            return true;
        }
    }

    // Case 3: 2–4 column horizontal step/status/nav strip (e.g. Amazon 4-step tracker or navbar links).
    let all_list_or_pct = cells.iter().all(|c| {
        c.attr("role").eq_ignore_ascii_case("listitem") || has_column_semantics(c)
    });
    if all_list_or_pct && total_text > 0 && text_lens.iter().all(|&l| l <= 64) {
        return true;
    }

    // Case 4: 2–3 column feature/product/story grid (with images and compact copy per column).
    if cells.len() <= 3 {
        let img_cols = cells.iter().filter(|c| has_visible_image(c, 0)).count();
        let explicit_cols = cells.iter().all(|c| has_column_semantics(c));
        if img_cols >= 2 && text_lens.iter().all(|&l| l <= 360) {
            return true;
        }
        if explicit_cols && img_cols >= 1 && text_lens.iter().all(|&l| l <= 420) {
            return true;
        }
    }
    false
}

/// Detects a CTA link button (`<a role="button">`, `<a style="background-color:...">`,
/// Braze/BeeFree `<a><span style="background-color:...">`, or painted button `<td>`/`<div>`/`<table>`).
pub(crate) fn detect_cta_button(
    node: &Node,
    preserve_colors: bool,
    outer_bg: u32,
    outer_fg: Option<u32>,
    outer_align: Align,
    base_url: Option<&str>,
) -> Option<DocBlock> {
    let styles = declarations(node.attr("style"));
    let class_lower = node.attr("class").to_ascii_lowercase();

    let is_full_width = |n: &Node, st: &[(String, String)]| -> bool {
        let cls = n.attr("class").to_ascii_lowercase();
        if cls.contains("fullwidth") || cls.contains("full-width") {
            return true;
        }
        let w_attr = n.attr("width").trim();
        if w_attr == "100%" {
            return true;
        }
        if style_prop(st, "width").is_some_and(|w| w.trim().starts_with("100%")) {
            return true;
        }
        style_prop(st, "display")
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("block"))
    };

    let build_btn = |href: String,
                     label: String,
                     bg: Option<u32>,
                     fg_hint: Option<u32>,
                     align: Align,
                     full_width: bool| {
        let trimmed = label.trim().to_string();
        if trimmed.is_empty() || trimmed.chars().count() > 56 {
            return None;
        }
        if preserve_colors {
            let eff_bg = bg.unwrap_or(0x171717);
            let fg = readable_on(eff_bg, fg_hint.or(outer_fg));
            Some(DocBlock::ButtonLink {
                label: trimmed,
                href,
                bg: Some(eff_bg),
                fg: Some(fg),
                align,
                full_width,
            })
        } else {
            Some(DocBlock::ButtonLink {
                label: trimmed,
                href,
                bg: None,
                fg: None,
                align: Align::Left,
                full_width: false,
            })
        }
    };

    if node.name == "a" {
        if has_visible_image(node, 0) {
            return None;
        }
        let href = sanitize_href_with_base(node.attr("href"), base_url)?;
        let raw_bg = background_of(node, &styles);
        let has_box_chrome = style_prop(&styles, "padding").is_some()
            || style_prop(&styles, "padding-left").is_some()
            || style_prop(&styles, "border-radius").is_some();
        // Keep explicit sender button fills even when a wrapper `<td>` repeats the same color!
        let own_bg = raw_bg.filter(|&c| c != outer_bg || (c != 0xFFFFFF && has_box_chrome));
        let role_btn = node.attr("role").eq_ignore_ascii_case("button")
            || class_lower.contains("button")
            || class_lower.contains("btn");
        let bordered_pill = border_color_of(node, &styles).is_some()
            && (style_prop(&styles, "padding").is_some()
                || style_prop(&styles, "padding-left").is_some())
            && style_prop(&styles, "border-radius").is_some();

        // Braze/BeeFree bulletproof button: `<a href><span style="background-color:...">Label</span></a>`
        let inner_painted = if own_bg.is_none() {
            find_painted_button_span(node, outer_bg)
        } else {
            None
        };

        if own_bg.is_some() || inner_painted.is_some() || role_btn || bordered_pill {
            let label = source_space(&undrawn(&node.plain_text_concat()));
            let bg = own_bg
                .or(inner_painted.map(|(b, _)| b))
                .or_else(|| (outer_bg != 0xFFFFFF && role_btn).then_some(outer_bg));
            let fg = style_prop(&styles, "color")
                .and_then(parse_css_color)
                .or(inner_painted.and_then(|(_, f)| f));
            let align = align_of_node(node, &styles).unwrap_or(outer_align);
            let fw = is_full_width(node, &styles);
            return build_btn(href, label, bg, fg, align, fw);
        }
        return None;
    }

    if matches!(node.name.as_str(), "td" | "th" | "div" | "table") {
        let own_bg = background_of(node, &styles).filter(|&c| c != outer_bg);
        let cls_btn = class_lower
            .split_whitespace()
            .any(|c| c.contains("button-area") || c.contains("button_block") || c == "st-button");
        if own_bg.is_none() && !cls_btn {
            return None;
        }
        let found = find_sole_text_link_with_style(node, 0, outer_bg)?;
        let link = found.link;
        if has_visible_image(link, 0) {
            return None;
        }
        let href = sanitize_href_with_base(link.attr("href"), base_url)?;
        let label = source_space(&undrawn(&link.plain_text_concat()));
        let link_styles = declarations(link.attr("style"));
        let link_bg = background_of(link, &link_styles)
            .filter(|&c| c != 0xFFFFFF)
            .or_else(|| find_painted_button_span(link, outer_bg).map(|(b, _)| b));
        let final_bg = link_bg.or(found.bg).or(own_bg);
        if final_bg.is_none() && !cls_btn {
            return None;
        }
        let fg = style_prop(&link_styles, "color")
            .and_then(parse_css_color)
            .or(found.fg)
            .or_else(|| style_prop(&styles, "color").and_then(parse_css_color));
        let fw = is_full_width(node, &styles) || found.full_width || is_full_width(link, &link_styles);
        // For inline pill buttons (`!fw`) inside a `<td>` (which often sets `align="center"` just
        // to center the text inside the pill itself), keep the enclosing container's `outer_align`.
        let align = if fw {
            align_of_node(link, &link_styles)
                .or(found.align)
                .or_else(|| align_of_node(node, &styles))
                .unwrap_or(outer_align)
        } else {
            outer_align
        };
        return build_btn(href, label, final_bg, fg, align, fw);
    }

    None
}

struct SoleLinkStyle<'a> {
    link: &'a Node,
    bg: Option<u32>,
    fg: Option<u32>,
    align: Option<Align>,
    full_width: bool,
}

fn find_sole_text_link_with_style(
    node: &Node,
    depth: usize,
    outer_bg: u32,
) -> Option<SoleLinkStyle<'_>> {
    struct Acc<'a> {
        link: Option<&'a Node>,
        bg: Option<u32>,
        fg: Option<u32>,
        align: Option<Align>,
        full_width: bool,
    }
    fn walk<'a>(node: &'a Node, depth: usize, outer_bg: u32, acc: &mut Acc<'a>) -> Result<(), ()> {
        if depth > 6 {
            return Err(());
        }
        for c in &node.children {
            if c.is_text() {
                if !source_space(&undrawn(&c.text)).trim().is_empty() {
                    return Err(());
                }
                continue;
            }
            if is_dropped_reader(&c.name) {
                continue;
            }
            let st = declarations(c.attr("style"));
            if is_hidden(c, &st) {
                continue;
            }
            if c.name == "a" {
                if acc.link.is_some() {
                    return Err(());
                }
                acc.link = Some(c);
            } else if matches!(
                c.name.as_str(),
                "tbody" | "tr" | "td" | "th" | "div" | "p" | "span" | "center" | "strong" | "b"
            ) {
                let c_bg = background_of(c, &st).filter(|&bg| bg != outer_bg && bg != 0xFFFFFF);
                let c_fg = style_prop(&st, "color").and_then(parse_css_color);
                let c_al = align_of_node(c, &st);
                let c_cls = c.attr("class").to_ascii_lowercase();
                let c_fw = c_cls.contains("fullwidth")
                    || c_cls.contains("full-width")
                    || c.attr("width").trim() == "100%";
                let had_link = acc.link.is_some();
                walk(c, depth + 1, outer_bg, acc)?;
                if !had_link && acc.link.is_some() {
                    if acc.bg.is_none() {
                        acc.bg = c_bg;
                    }
                    if acc.fg.is_none() {
                        acc.fg = c_fg;
                    }
                    if acc.align.is_none() {
                        acc.align = c_al;
                    }
                    acc.full_width |= c_fw;
                }
            } else {
                return Err(());
            }
        }
        Ok(())
    }
    let mut acc = Acc {
        link: None,
        bg: None,
        fg: None,
        align: None,
        full_width: false,
    };
    walk(node, depth, outer_bg, &mut acc).ok()?;
    Some(SoleLinkStyle {
        link: acc.link?,
        bg: acc.bg,
        fg: acc.fg,
        align: acc.align,
        full_width: acc.full_width,
    })
}

fn find_painted_button_span(link: &Node, outer_bg: u32) -> Option<(u32, Option<u32>)> {
    for c in &link.children {
        if c.is_element() && matches!(c.name.as_str(), "span" | "div" | "strong" | "b") {
            let st = declarations(c.attr("style"));
            if let Some(bg) = background_of(c, &st).filter(|&bg| bg != outer_bg) {
                let has_pad_or_radius = style_prop(&st, "border-radius").is_some()
                    || style_prop(&st, "padding").is_some()
                    || style_prop(&st, "padding-left").is_some()
                    || style_prop(&st, "display")
                        .is_some_and(|d| d.to_ascii_lowercase().contains("block"));
                if has_pad_or_radius {
                    let fg = style_prop(&st, "color").and_then(parse_css_color);
                    return Some((bg, fg));
                }
            }
            if let Some(hit) = find_painted_button_span(c, outer_bg) {
                return Some(hit);
            }
        }
    }
    None
}

fn is_square_avatar(width: Option<u16>, height: Option<u16>, node: &Node) -> bool {
    let (Some(w), Some(h)) = (width, height) else {
        return false;
    };
    // Only mark medium square merchant/user icons (28..=56px) as avatars — never tiny <= 24px UI checkmarks!
    if !(28..=56).contains(&w) || !(28..=56).contains(&h) {
        return false;
    }
    // Must be roughly square (reject wide brand logos like 72x29 or 56x20).
    let (lo, hi) = (w.min(h) as u32, w.max(h) as u32);
    if hi * 4 > lo * 5 {
        return false;
    }
    let st = declarations(node.attr("style"));
    let has_radius = style_prop(&st, "border-radius")
        .is_some_and(|r| r.contains('%') || parse_px_clamped(r.split_whitespace().next().unwrap_or(""), 50) >= 6);
    let alt_lc = node.attr("alt").to_ascii_lowercase();
    has_radius
        || w <= 44
        || alt_lc.contains("logo")
        || alt_lc.contains("avatar")
        || alt_lc.contains("icon")
}

fn cell_picture_count(node: &Node, allow_headings: bool, depth: usize) -> Option<usize> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut count = 0usize;
    for c in &node.children {
        if c.is_text() {
            continue;
        }
        match c.name.as_str() {
            "img" => count += 1,
            "a" | "span" | "b" | "strong" | "i" | "em" | "small" | "font" | "br" | "p" | "div"
            | "center" => {
                count += cell_picture_count(c, allow_headings, depth + 1)?;
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if allow_headings => {
                count += cell_picture_count(c, allow_headings, depth + 1)?;
            }
            _ => return None,
        }
    }
    Some(count)
}

pub(crate) fn is_picture_row(row: &Node) -> bool {
    if row.name != "tr" {
        return false;
    }
    let mut pics = 0usize;
    for c in &row.children {
        if c.is_text() {
            continue;
        }
        if !matches!(c.name.as_str(), "td" | "th") {
            return false;
        }
        let text_len = c.plain_text_concat().trim().chars().count();
        match cell_picture_count(c, false, 0) {
            Some(0) if text_len == 0 => {}
            Some(n) if n > 0 && text_len <= 80 => pics += 1,
            _ => return false,
        }
    }
    pics >= 2
}

pub(crate) fn resolve_image_node(
    node: &Node,
    link: Option<String>,
    align: Align,
    ctx: &mut ReaderCtx<'_>,
) -> Option<DocBlock> {
    if is_tracking_pixel(node) {
        return None;
    }
    let raw_src = node.attr("src");
    let (kind, resolved_src) = classify_image_src_with_base(raw_src, ctx.base_url.as_deref());
    let alt = source_space(&undrawn(node.attr("alt")))
        .trim()
        .to_string();
    let attr_w = parse_image_dim(node, "width", 1600);
    let attr_h = parse_image_dim(node, "height", 1600);

    match kind {
        ImageSrcKind::Cid => {
            if ctx.image_count >= ctx.max_images {
                return None;
            }
            let cid = normalize_cid(raw_src);
            let local_path = ctx.resolver.cid_paths.get(&cid).cloned();
            let hash = format!("cid:{}", cid);
            ctx.image_count += 1;
            let is_avatar = is_square_avatar(attr_w, attr_h, node);
            Some(DocBlock::Image {
                hash,
                source_url: None,
                local_path,
                alt,
                width: attr_w,
                height: attr_h,
                link,
                align,
                is_avatar,
                failed: false,
            })
        }
        ImageSrcKind::Remote => {
            if ctx.image_count >= ctx.max_images {
                return None;
            }
            let full_url = resolved_src;
            let hash = url_hash(&full_url);
            ctx.record_remote_url(&full_url);
            let cached = ctx.resolver.remote_cache.get(&hash);
            let (local_path, width, height) = match cached {
                Some((p, cw, ch)) => {
                    let (w, h) = resolve_image_dims(attr_w, attr_h, *cw, *ch);
                    (Some(p.clone()), w, h)
                }
                None => (None, attr_w, attr_h),
            };
            ctx.image_count += 1;
            let is_avatar = is_square_avatar(width, height, node);
            Some(DocBlock::Image {
                hash,
                source_url: Some(full_url),
                local_path,
                alt,
                width,
                height,
                link,
                align,
                is_avatar,
                failed: false,
            })
        }
        ImageSrcKind::DataRaster => {
            if ctx.image_count >= ctx.max_images {
                return None;
            }
            let norm = resolved_src;
            let hash = url_hash(&norm);
            let cached = ctx.resolver.remote_cache.get(&hash);
            let (local_path, width, height) = match cached {
                Some((p, cw, ch)) => {
                    let (w, h) = resolve_image_dims(attr_w, attr_h, *cw, *ch);
                    (Some(p.clone()), w, h)
                }
                None => {
                    if !ctx.inline_data_uris.iter().any(|(h, _)| h == &hash) {
                        ctx.inline_data_uris.push((hash.clone(), norm));
                    }
                    (None, attr_w, attr_h)
                }
            };
            ctx.image_count += 1;
            let is_avatar = is_square_avatar(width, height, node);
            Some(DocBlock::Image {
                hash,
                source_url: None,
                local_path,
                alt,
                width,
                height,
                link,
                align,
                is_avatar,
                failed: false,
            })
        }
        ImageSrcKind::None | ImageSrcKind::Unsafe => None,
    }
}

fn media_candidate_score(kind: MediaKind, mime: Option<&str>, url: &str) -> u8 {
    let mime_base = mime
        .map(|m| m.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty());
    let path_ext = url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path()
                .rsplit('/')
                .next()
                .and_then(|seg| seg.rsplit_once('.'))
                .map(|(_, ext)| ext.to_ascii_lowercase())
        });
    match kind {
        MediaKind::Video => match (mime_base.as_deref(), path_ext.as_deref()) {
            (Some("video/mp4"), _) | (None, Some("mp4" | "m4v")) => 100,
            (Some("video/quicktime"), _) | (None, Some("mov")) => 90,
            (Some("application/vnd.apple.mpegurl" | "application/x-mpegurl"), _)
            | (None, Some("m3u8")) => 80,
            (Some("video/webm"), _) | (None, Some("webm")) => 50,
            (Some("video/ogg"), _) | (None, Some("ogv")) => 40,
            (Some(m), _) if m.starts_with("video/") => 45,
            _ => 30,
        },
        MediaKind::Audio => match (mime_base.as_deref(), path_ext.as_deref()) {
            (Some("audio/mpeg" | "audio/mp3"), _) | (None, Some("mp3")) => 100,
            (Some("audio/mp4" | "audio/aac" | "audio/x-m4a"), _) | (None, Some("m4a" | "aac")) => 95,
            (Some("audio/wav" | "audio/x-wav" | "audio/wave"), _) | (None, Some("wav")) => 85,
            (Some("audio/flac"), _) | (None, Some("flac")) => 80,
            (Some("audio/ogg" | "audio/opus"), _) | (None, Some("ogg" | "oga" | "opus")) => 70,
            (Some("audio/webm"), _) | (None, Some("weba" | "webm")) => 55,
            (Some(m), _) if m.starts_with("audio/") => 45,
            _ => 30,
        },
    }
}

/// Resolves a `<video>` or `<audio>` element into a native `DocBlock::Media` (or clickable link
/// fallback if per-document media quota is exceeded). Picks the highest-compatibility public
/// `http(s)` source across the element's `src` and child `<source>` elements.
pub(crate) fn resolve_media_node(node: &Node, ctx: &mut ReaderCtx<'_>) -> Option<DocBlock> {
    if !ctx.allow_media {
        return None;
    }
    let kind = match node.name.as_str() {
        "video" => MediaKind::Video,
        "audio" => MediaKind::Audio,
        _ => return None,
    };

    let mut candidates: Vec<(u8, usize, String, Option<String>)> = Vec::new();
    let mut push_candidate = |raw_src: &str, raw_type: &str, idx: usize| {
        if raw_src.trim().is_empty() {
            return;
        }
        let Some(clean_url) = sanitize_media_url(raw_src, ctx.base_url.as_deref()) else {
            return;
        };
        let mime = (!raw_type.trim().is_empty()).then(|| raw_type.trim().to_string());
        let score = media_candidate_score(kind, mime.as_deref(), &clean_url);
        candidates.push((score, idx, clean_url, mime));
    };

    push_candidate(node.attr("src"), node.attr("type"), 0);
    for (idx, child) in node.children.iter().enumerate() {
        if child.is_element() && child.name == "source" {
            push_candidate(child.attr("src"), child.attr("type"), idx + 1);
        }
    }

    // Highest compatibility score wins; preserve document order on tie.
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let (_, _, src_url, mime_type) = candidates.into_iter().next()?;

    let fallback_label = match kind {
        MediaKind::Video => "Open video ↗".to_string(),
        MediaKind::Audio => "Open audio ↗".to_string(),
    };

    if ctx.media_count >= ctx.max_media {
        return Some(DocBlock::ButtonLink {
            label: fallback_label,
            href: src_url,
            bg: None,
            fg: None,
            align: Align::Left,
            full_width: false,
        });
    }

    let (poster_hash, poster_url, poster_local_path, poster_dims) = if kind == MediaKind::Video {
        let raw_poster = node.attr("poster");
        let (pkind, resolved_poster) =
            classify_image_src_with_base(raw_poster, ctx.base_url.as_deref());
        if pkind == ImageSrcKind::Remote && !resolved_poster.is_empty() {
            let phash = url_hash(&resolved_poster);
            ctx.record_remote_url(&resolved_poster);
            let cached = ctx.resolver.remote_cache.get(&phash);
            let (local_path, dims) = match cached {
                Some((p, w, h)) => (Some(p.clone()), Some((*w, *h))),
                None => (None, None),
            };
            (Some(phash), Some(resolved_poster), local_path, dims)
        } else {
            (None, None, None, None)
        }
    } else {
        (None, None, None, None)
    };

    let attr_w = parse_image_dim(node, "width", 1600);
    let attr_h = parse_image_dim(node, "height", 1600);
    let (width, height) = match (attr_w, attr_h, poster_dims) {
        (Some(w), Some(h), _) => (Some(w), Some(h)),
        (w, h, Some((pw, ph))) => resolve_image_dims(w, h, pw, ph),
        (w, h, None) => (w, h),
    };

    let media_id = format!("{}-{}", &url_hash(&src_url)[..16], ctx.media_count);
    ctx.media_count += 1;

    Some(DocBlock::Media {
        media_id,
        kind,
        src_url,
        mime_type,
        poster_hash,
        poster_url,
        poster_local_path,
        width,
        height,
        autoplay: node.has("autoplay"),
        muted: node.has("muted"),
        looping: node.has("loop"),
        fallback_label,
    })
}

fn build_data_table(table: &Node, ctx: &mut ReaderCtx<'_>, depth: usize) -> Option<DocBlock> {
    let role = table.attr("role").trim().to_ascii_lowercase();
    if role == "presentation" || role == "none" {
        return None;
    }
    let cls = table.attr("class").to_ascii_lowercase();
    if cls.split_whitespace().any(|c| {
        c.contains("spacer")
            || c.contains("preheader")
            || c.contains("footer")
            || c.contains("header")
            || c.contains("wrapper")
            || c.contains("container")
            || c.contains("button")
    }) {
        return None;
    }
    let mut raw_rows = Vec::new();
    collect_own_rows(table, &mut raw_rows);
    if raw_rows.is_empty() || raw_rows.len() > 40 {
        return None;
    }
    let mut grid: Vec<Vec<&Node>> = Vec::new();
    for r in raw_rows {
        let r_st = declarations(r.attr("style"));
        if is_hidden(r, &r_st) {
            continue;
        }
        let cells: Vec<&Node> = r
            .children
            .iter()
            .filter(|c| c.is_element() && matches!(c.name.as_str(), "td" | "th"))
            .collect();
        if cells.len() > 8 {
            return None;
        }
        if !cells.is_empty() && !cells.iter().all(|c| is_furniture_cell(c)) {
            grid.push(cells);
        }
    }
    if grid.len() < 2 {
        return None;
    }
    let max_cols = grid.iter().map(Vec::len).max().unwrap_or(0);
    for col in (0..max_cols).rev() {
        if grid
            .iter()
            .all(|r| r.get(col).is_none_or(|cell| is_furniture_cell(cell)))
        {
            for r in &mut grid {
                if col < r.len() {
                    r.remove(col);
                }
            }
        }
    }
    // Re-prune rows that became empty after removing furniture columns.
    grid.retain(|r| !r.is_empty() && !r.iter().all(|c| is_furniture_cell(c)));
    let cols_left = grid.iter().map(Vec::len).max().unwrap_or(0);
    let multi_nonempty_rows = grid
        .iter()
        .filter(|r| r.iter().filter(|c| !is_furniture_cell(c)).count() >= 2)
        .count();
    if grid.len() < 2 || cols_left < 2 || multi_nonempty_rows < 2 {
        return None;
    }
    // Check if header row exists (`th`) or compact numeric/data cells.
    let has_th = grid
        .first()
        .is_some_and(|r| r.iter().any(|c| c.name == "th"));
    let has_thead = table
        .children
        .iter()
        .any(|c| c.is_element() && matches!(c.name.as_str(), "thead" | "caption"));
    let all_cells: Vec<&Node> = grid.iter().flat_map(|r| r.iter().copied()).collect();
    let max_cell_len = all_cells
        .iter()
        .map(|c| source_space(&undrawn(&c.plain_text_concat())).trim().chars().count())
        .max()
        .unwrap_or(0);
    // Reject image-only layout tables without headers (handled as Columns/images instead!).
    if !has_th && !has_thead && max_cell_len == 0 {
        return None;
    }
    if !has_th && !has_thead && max_cell_len > 140 {
        return None;
    }
    if all_cells
        .iter()
        .any(|c| c.children.iter().any(|ch| ch.is_element() && ch.name == "table"))
    {
        return None;
    }

    let mut headers: Vec<Vec<InlineSpan>> = Vec::new();
    let mut rows: Vec<Vec<Vec<InlineSpan>>> = Vec::new();
    for (row_idx, row_cells) in grid.into_iter().enumerate() {
        let mut built_row = Vec::with_capacity(row_cells.len());
        for cell in row_cells {
            let blocks = build_blocks(cell, ctx, false, depth + 1);
            built_row.push(flatten_blocks_to_spans(blocks));
        }
        if row_idx == 0 && (has_th || has_thead) {
            headers = built_row;
        } else {
            rows.push(built_row);
        }
    }
    if headers.is_empty() && rows.is_empty() {
        return None;
    }
    Some(DocBlock::Table {
        headers,
        rows,
        col_aligns: Vec::new(),
    })
}

pub(crate) fn flatten_blocks_to_spans(blocks: Vec<DocBlock>) -> Vec<InlineSpan> {
    let mut out = Vec::new();
    for b in blocks {
        match b {
            DocBlock::Paragraph { spans, .. } | DocBlock::Heading { spans, .. } => {
                if !out.is_empty() {
                    out.push(InlineSpan::LineBreak);
                }
                out.extend(spans);
            }
            DocBlock::Image {
                hash,
                source_url,
                local_path,
                alt,
                width,
                height,
                link,
                failed,
                ..
            } => {
                out.push(InlineSpan::InlineImage {
                    hash,
                    source_url,
                    local_path,
                    alt,
                    width: width.unwrap_or(64).min(120),
                    height: height.unwrap_or(64).min(120),
                    link,
                    failed,
                });
            }
            DocBlock::ButtonLink { label, href, .. } => {
                if !out.is_empty() {
                    out.push(InlineSpan::plain(" "));
                }
                out.push(InlineSpan::Text {
                    text: label,
                    bold: true,
                    italic: false,
                    underline: false,
                    strike: false,
                    code: false,
                    color: None,
                    link: Some(href),
                });
            }
            DocBlock::CodeBlock { text } => {
                if !out.is_empty() {
                    out.push(InlineSpan::LineBreak);
                }
                out.push(InlineSpan::Text {
                    text,
                    bold: false,
                    italic: false,
                    underline: false,
                    strike: false,
                    code: true,
                    color: None,
                    link: None,
                });
            }
            _ => {}
        }
    }
    trim_spans(&mut out);
    out
}

fn collect_pre_text(node: &Node, out: &mut String, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    for c in &node.children {
        if c.is_text() {
            if !c.raw {
                out.push_str(&c.text);
            }
            continue;
        }
        if is_dropped_reader(&c.name) {
            continue;
        }
        if c.name == "br" {
            out.push('\n');
        } else {
            collect_pre_text(c, out, depth + 1);
        }
    }
}

fn walk_reader(
    node: &Node,
    out: &mut BlockBuilder,
    style: &InlineStyle,
    ctx: &mut ReaderCtx<'_>,
    allow_tables: bool,
    depth: usize,
) {
    if depth > MAX_DEPTH {
        return;
    }
    if node.is_text() {
        if !node.raw {
            out.push_text(&node.text, style);
        }
        return;
    }
    let name = node.name.as_str();
    if ctx.allow_media && matches!(name, "video" | "audio") {
        let styles = declarations(node.attr("style"));
        if is_hidden(node, &styles) {
            return;
        }
        if let Some(media_block) = resolve_media_node(node, ctx) {
            out.flush_paragraph();
            out.blocks.push(media_block);
            return;
        }
        // No playable public media source: render fallback HTML children (e.g. `<a href>` link).
        for child in &node.children {
            if !matches!(child.name.as_str(), "source" | "track") {
                walk_reader(child, out, style, ctx, allow_tables, depth + 1);
            }
        }
        return;
    }
    if is_dropped_reader(name) {
        return;
    }
    let styles = declarations(node.attr("style"));
    if is_hidden(node, &styles) {
        return;
    }

    // Detect clean CTA buttons in Reader mode (monochrome pill button).
    if style.link.is_none()
        && let Some(btn) =
            detect_cta_button(node, false, 0xFFFFFF, None, Align::Left, ctx.base_url.as_deref())
    {
        out.flush_paragraph();
        out.blocks.push(btn);
        return;
    }

    match name {
        "br" => out.push_br(),
        "hr" => {
            out.flush_paragraph();
            out.blocks.push(DocBlock::Rule);
        }
        "img" => {
            if let Some(img_block) =
                resolve_image_node(node, style.link.clone(), Align::Left, ctx)
            {
                let is_small_inline = matches!(
                    &img_block,
                    DocBlock::Image {
                        width: Some(w),
                        height: Some(h),
                        ..
                    } if *w <= 48 && *h <= 48
                );
                if is_small_inline
                    && out.has_content
                    && let DocBlock::Image {
                        hash,
                        source_url,
                        local_path,
                        alt,
                        width,
                        height,
                        link,
                        failed,
                        ..
                    } = img_block
                {
                    out.push_inline_image(
                        InlineSpan::InlineImage {
                            hash,
                            source_url,
                            local_path,
                            alt,
                            width: width.unwrap_or(24),
                            height: height.unwrap_or(24),
                            link,
                            failed,
                        },
                        style,
                    );
                } else {
                    out.flush_paragraph();
                    out.blocks.push(img_block);
                }
            } else {
                let alt = source_space(&undrawn(node.attr("alt")));
                if !alt.trim().is_empty() && !is_tracking_pixel(node) {
                    out.push_text(alt.trim(), style);
                }
            }
        }
        "a" => {
            let mut next = style.clone();
            if next.link.is_none()
                && let Some(href) = sanitize_href_with_base(node.attr("href"), ctx.base_url.as_deref())
            {
                next.link = Some(href);
            }
            for c in &node.children {
                walk_reader(c, out, &next, ctx, allow_tables, depth + 1);
            }
        }
        "b" | "strong" => {
            let mut next = style.clone();
            next.bold = true;
            for c in &node.children {
                walk_reader(c, out, &next, ctx, allow_tables, depth + 1);
            }
        }
        "i" | "em" | "cite" | "dfn" | "var" => {
            let mut next = style.clone();
            next.italic = true;
            for c in &node.children {
                walk_reader(c, out, &next, ctx, allow_tables, depth + 1);
            }
        }
        "u" | "ins" => {
            let mut next = style.clone();
            next.underline = true;
            for c in &node.children {
                walk_reader(c, out, &next, ctx, allow_tables, depth + 1);
            }
        }
        "s" | "strike" | "del" => {
            let mut next = style.clone();
            next.strike = true;
            for c in &node.children {
                walk_reader(c, out, &next, ctx, allow_tables, depth + 1);
            }
        }
        "code" | "kbd" | "samp" | "tt" => {
            let mut next = style.clone();
            next.code = true;
            for c in &node.children {
                walk_reader(c, out, &next, ctx, allow_tables, depth + 1);
            }
        }
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = name.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
            emit_heading(node, out, ctx, allow_tables, level, false, depth);
        }
        "pre" => {
            out.flush_paragraph();
            let mut text = String::new();
            collect_pre_text(node, &mut text, depth + 1);
            let trimmed = text.trim_start_matches('\n').trim_end();
            if !trimmed.is_empty() {
                out.blocks.push(DocBlock::CodeBlock {
                    text: trimmed.to_string(),
                });
            }
        }
        "ul" | "ol" => {
            out.flush_paragraph();
            let mut items = Vec::new();
            collect_list_items(node, &mut items, ctx, allow_tables, depth + 1);
            if items.is_empty() {
                for c in &node.children {
                    walk_reader(c, out, style, ctx, allow_tables, depth + 1);
                }
                out.flush_paragraph();
            } else {
                out.blocks.push(DocBlock::List {
                    ordered: name == "ol",
                    items,
                });
            }
        }
        "table" => {
            out.flush_paragraph();
            if allow_tables
                && is_grid_table(node)
                && let Some(tbl) = build_data_table(node, ctx, depth + 1)
            {
                out.blocks.push(tbl);
                return;
            }
            for c in &node.children {
                walk_reader(c, out, style, ctx, allow_tables, depth + 1);
            }
            out.flush_paragraph();
        }
        "tr" => {
            if allow_tables && (is_picture_row(node) || is_semantic_columns_row(node)) {
                out.flush_paragraph();
                let mut cols = Vec::new();
                for c in &node.children {
                    if c.is_element()
                        && matches!(c.name.as_str(), "td" | "th")
                        && !is_furniture_cell(c)
                    {
                        let c_st = declarations(c.attr("style"));
                        let cell_align = align_of_node(c, &c_st);
                        let mut cell_blocks = build_blocks(c, ctx, false, depth + 1);
                        if cell_align == Some(Align::Right) {
                            for b in &mut cell_blocks {
                                if let DocBlock::Paragraph { align, .. } = b {
                                    *align = Align::Right;
                                }
                            }
                        }
                        if !cell_blocks.is_empty() {
                            cols.push(cell_blocks);
                        }
                    }
                }
                if cols.len() >= 2 {
                    out.blocks.push(DocBlock::Columns { cols });
                    return;
                }
            }
            // Omamail heuristic: join short single-paragraph cells on one line (<= 160 chars).
            let cells: Vec<&Node> = node
                .children
                .iter()
                .filter(|c| {
                    c.is_element()
                        && matches!(c.name.as_str(), "td" | "th")
                        && !is_furniture_cell(c)
                })
                .collect();
            let cell_has_inferred_heading = cells
                .iter()
                .any(|c| inferred_heading_level(&declarations(c.attr("style"))).is_some());
            if !cells.is_empty() && !cell_has_inferred_heading && style.link.is_none() {
                let built: Vec<Vec<DocBlock>> = cells
                    .iter()
                    .map(|c| build_blocks(c, ctx, allow_tables, depth + 1))
                    .collect();
                let all_simple = built.iter().all(|b| {
                    b.is_empty()
                        || (b.len() == 1
                            && matches!(
                                &b[0],
                                DocBlock::Paragraph { spans, .. }
                                    if !spans.iter().any(|s| matches!(s, InlineSpan::LineBreak))
                            ))
                });
                if all_simple {
                    let mut combined = Vec::new();
                    for b in &built {
                        if let Some(DocBlock::Paragraph { spans, .. }) = b.first() {
                            if !combined.is_empty() {
                                combined.push(InlineSpan::plain(" · "));
                            }
                            combined.extend(spans.clone());
                        }
                    }
                    if !combined.is_empty() && spans_char_len(&combined) <= 160 {
                        out.flush_paragraph();
                        out.blocks.push(DocBlock::Paragraph {
                            align: Align::Left,
                            truncate: false,
                            spans: combined,
                        });
                        return;
                    }
                }
                out.flush_paragraph();
                for b in built {
                    out.blocks.extend(b);
                }
                return;
            }
            out.flush_paragraph();
            for c in &node.children {
                walk_reader(c, out, style, ctx, allow_tables, depth + 1);
            }
            out.flush_paragraph();
        }
        _ => {
            if is_quote_container(node) {
                out.flush_paragraph();
                let inner = build_blocks(node, ctx, allow_tables, depth + 1);
                if !inner.is_empty() {
                    let is_email_history = node.name != "blockquote"
                        || node.attr("type").eq_ignore_ascii_case("cite")
                        || node.attr("class").to_ascii_lowercase().contains("gmail_quote");
                    let toggle_id = ctx.alloc_quote_id();
                    out.blocks.push(DocBlock::Quote {
                        toggle_id,
                        collapsed_label: is_email_history.then(|| "Show quoted text".into()),
                        expanded: !is_email_history,
                        blocks: inner,
                    });
                }
                return;
            }

            let is_block = is_table_part(name)
                || matches!(
                    name,
                    "div"
                        | "p"
                        | "section"
                        | "article"
                        | "aside"
                        | "header"
                        | "footer"
                        | "main"
                        | "nav"
                        | "center"
                        | "form"
                        | "fieldset"
                        | "figure"
                        | "figcaption"
                        | "address"
                        | "dl"
                        | "dt"
                        | "dd"
                        | "caption"
                        | "legend"
                        | "details"
                        | "summary"
                );
            let next_style = if is_bold_weight(&styles, 600) {
                let mut ns = style.clone();
                ns.bold = true;
                ns
            } else {
                style.clone()
            };
            if is_block {
                if style.link.is_none()
                    && let Some(level) = inferred_heading_level(&styles)
                {
                    emit_heading(node, out, ctx, allow_tables, level, true, depth);
                    return;
                }
                out.flush_paragraph();
                for c in &node.children {
                    walk_reader(c, out, &next_style, ctx, allow_tables, depth + 1);
                }
                out.flush_paragraph();
            } else {
                for c in &node.children {
                    walk_reader(c, out, &next_style, ctx, allow_tables, depth + 1);
                }
            }
        }
    }
}

fn emit_heading(
    node: &Node,
    out: &mut BlockBuilder,
    ctx: &mut ReaderCtx<'_>,
    allow_tables: bool,
    level: u8,
    single_para_only: bool,
    depth: usize,
) {
    out.flush_paragraph();
    let inner = build_blocks(node, ctx, allow_tables, depth + 1);
    let eligible = (!single_para_only || inner.len() <= 1)
        && inner
            .iter()
            .all(|b| matches!(b, DocBlock::Paragraph { .. }));
    if eligible {
        let mut combined = Vec::new();
        for b in &inner {
            if let DocBlock::Paragraph { spans, .. } = b {
                if !combined.is_empty() {
                    combined.push(InlineSpan::plain(" "));
                }
                combined.extend(spans.clone());
            }
        }
        trim_spans(&mut combined);
        if !combined.is_empty() && spans_char_len(&combined) <= 120 {
            out.blocks.push(DocBlock::Heading {
                level,
                align: Align::Left,
                spans: combined,
            });
            return;
        }
    }
    out.blocks.extend(inner);
}

fn collect_list_items(
    node: &Node,
    items: &mut Vec<Vec<DocBlock>>,
    ctx: &mut ReaderCtx<'_>,
    allow_tables: bool,
    depth: usize,
) {
    if depth > MAX_DEPTH {
        return;
    }
    for c in &node.children {
        if !c.is_element() || is_dropped_reader(&c.name) {
            continue;
        }
        if c.name == "li" {
            let blocks = build_blocks(c, ctx, allow_tables, depth + 1);
            if !blocks.is_empty() {
                items.push(blocks);
            }
        } else {
            collect_list_items(c, items, ctx, allow_tables, depth + 1);
        }
    }
}

pub(crate) fn build_blocks(
    node: &Node,
    ctx: &mut ReaderCtx<'_>,
    allow_tables: bool,
    depth: usize,
) -> Vec<DocBlock> {
    if node.is_element() && is_hidden(node, &declarations(node.attr("style"))) {
        return Vec::new();
    }
    let mut b = BlockBuilder::default();
    let base = InlineStyle::default();
    for c in &node.children {
        walk_reader(c, &mut b, &base, ctx, allow_tables, depth);
    }
    b.flush_paragraph();
    b.blocks
}

/// Projects a parsed DOM into an Omamail-style pure-monochrome Reader View `RichDoc`.
pub fn build_reader_doc(root: &Node, resolver: &ImageResolver) -> PreparedDoc {
    build_reader_doc_with_options(root, resolver, &HtmlOptions::default())
}

/// Projects a parsed DOM into Reader View with explicit [`HtmlOptions`] (`base_url`, `allow_media`).
pub fn build_reader_doc_with_options(
    root: &Node,
    resolver: &ImageResolver,
    opts: &HtmlOptions,
) -> PreparedDoc {
    let mut ctx = ReaderCtx::new_with_options(resolver, opts);
    let blocks = build_blocks(root, &mut ctx, true, 0);
    PreparedDoc {
        doc: RichDoc {
            mode: DocMode::Reader,
            fallback_note: None,
            blocks,
        },
        remote_image_urls: ctx.remote_urls,
        inline_data_uris: ctx.inline_data_uris,
    }
}
