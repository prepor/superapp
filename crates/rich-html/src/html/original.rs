//! Omamail-inspired Original View builder: preserves sender cards/fills, CTA buttons,
//! 2–3 column newsletter story rows & picture grids, alignment, and WCAG >= 3.0:1
//! contrast-checked colors — natively in `RichDoc` with zero WebView.

use superapp_core::ui::{
    Align, BarChartColumn, BarSegment, DocBlock, DocMode, InlineSpan, RichDoc,
};

use super::policy::{
    background_of, border_color_of, css_float, declarations, explicit_height_px,
    explicit_width_px, has_horizontal_border, has_margin_left_auto, is_bold_weight,
    is_explicitly_hidden_box, is_flex_row, is_hidden, is_mjml_or_inline_column,
    is_single_line_ellipsis, is_thin_divider_box, is_tracking_pixel, parse_css_color,
    parse_percent_width, parse_px_clamped, parse_small_box_dim_px, readable_on,
    sanitize_href_with_base, source_space, split_bare_urls, style_prop, undrawn,
};
use super::reader::{
    HtmlOptions, ImageResolver, PreparedDoc, ReaderCtx, align_of_node, build_reader_doc_with_options,
    collect_own_rows, detect_cta_button, flatten_blocks_to_spans, inferred_heading_level,
    is_dropped_reader, is_furniture_cell, is_grid_table, is_picture_row, is_quote_container,
    is_semantic_columns_row, is_table_part, resolve_image_node, resolve_media_node, spans_char_len,
    spans_meaningful, trim_spans,
};
use super::tree::{MAX_DEPTH, Node};

/// Complexity thresholds keeping pathological DOMs bounded while handling real modern
/// responsive HTML emails (Stripe/Braze/BeeFree/MJML typically nest 6..12 layout tables).
const MAX_ORIGINAL_CHARS: usize = 300_000;
const MAX_ORIGINAL_ELEMENTS: usize = 8_000;
const MAX_ORIGINAL_TABLES: usize = 400;
const MAX_ORIGINAL_TABLE_DEPTH: usize = 16;
const STORY_TEXT_LIMIT: usize = 360;

#[derive(Default)]
struct Complexity {
    chars: usize,
    elements: usize,
    tables: usize,
    max_table_depth: usize,
}

fn measure_complexity(node: &Node, stats: &mut Complexity, table_depth: usize, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    if node.is_text() {
        if !node.raw {
            stats.chars = stats.chars.saturating_add(node.text.len());
        }
        return;
    }
    if is_dropped_reader(&node.name) {
        return;
    }
    if node.is_element() {
        stats.elements = stats.elements.saturating_add(1);
    }
    let next_table_depth = if node.name == "table" {
        stats.tables = stats.tables.saturating_add(1);
        let d = table_depth + 1;
        stats.max_table_depth = stats.max_table_depth.max(d);
        d
    } else {
        table_depth
    };
    for c in &node.children {
        measure_complexity(c, stats, next_table_depth, depth + 1);
    }
}

fn is_too_heavy(root: &Node) -> bool {
    let mut stats = Complexity::default();
    measure_complexity(root, &mut stats, 0, 0);
    stats.chars > MAX_ORIGINAL_CHARS
        || stats.elements > MAX_ORIGINAL_ELEMENTS
        || stats.tables > MAX_ORIGINAL_TABLES
        || stats.max_table_depth > MAX_ORIGINAL_TABLE_DEPTH
}

#[derive(Clone, Copy, Debug)]
struct BoxContext {
    /// Active light-safe surface background (`0xFFFFFF` by default).
    bg: u32,
    /// True if an ancestor painted an explicit background.
    has_bg: bool,
    /// Inherited sender foreground color (before contrast clamping).
    sender_fg: Option<u32>,
    /// Effective alignment.
    align: Align,
    /// True when `align` came from HTML `align="center"` / `<center>` (resets inside nested tables, as in Chrome/Omamail).
    align_by_attr: bool,
    /// Inherited bold font-weight from block container (`<td>`, `<div>`, `<p>`).
    bold: bool,
}

impl Default for BoxContext {
    fn default() -> Self {
        Self {
            bg: 0xFFFFFF,
            has_bg: false,
            sender_fg: None,
            align: Align::Left,
            align_by_attr: false,
            bold: false,
        }
    }
}

#[derive(Clone, Default)]
struct OrigInlineStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    code: bool,
    color: Option<u32>,
    link: Option<String>,
}

struct OrigBuilder {
    blocks: Vec<DocBlock>,
    spans: Vec<InlineSpan>,
    align: Align,
    pending_space: bool,
    has_content: bool,
}

impl OrigBuilder {
    fn new(align: Align) -> Self {
        Self {
            blocks: Vec::new(),
            spans: Vec::new(),
            align,
            pending_space: false,
            has_content: false,
        }
    }

    fn push_text(&mut self, raw: &str, style: &OrigInlineStyle, box_ctx: BoxContext) {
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
        let eff_fg = style.color.or(box_ctx.sender_fg);
        let safe_color = eff_fg.map(|fg| readable_on(box_ctx.bg, Some(fg)));

        if style.link.is_some() || style.code {
            self.emit_space(style, safe_color);
            self.append_run(core, style, safe_color, style.link.clone());
        } else {
            for (idx, (seg, href)) in split_bare_urls(core).into_iter().enumerate() {
                if idx == 0 {
                    self.emit_space(style, safe_color);
                }
                if !seg.is_empty() {
                    self.append_run(&seg, style, safe_color, href);
                }
            }
        }
        self.has_content = true;
        self.pending_space = ends_space;
    }

    fn emit_space(&mut self, style: &OrigInlineStyle, color: Option<u32>) {
        if !self.pending_space || !self.has_content {
            return;
        }
        self.pending_space = false;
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
            color,
            link: None,
        });
    }

    fn append_run(
        &mut self,
        text: &str,
        style: &OrigInlineStyle,
        color: Option<u32>,
        link: Option<String>,
    ) {
        if let Some(InlineSpan::Text {
            text: prev,
            bold,
            italic,
            underline,
            strike,
            code,
            color: prev_color,
            link: prev_link,
        }) = self.spans.last_mut()
            && *bold == style.bold
            && *italic == style.italic
            && *underline == style.underline
            && *strike == style.strike
            && *code == style.code
            && *prev_color == color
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
            color,
            link,
        });
    }

    fn push_br(&mut self) {
        if !self.has_content || matches!(self.spans.last(), Some(InlineSpan::LineBreak)) {
            return;
        }
        self.spans.push(InlineSpan::LineBreak);
        self.pending_space = false;
    }

    fn ends_with_ascii_digit(&self) -> bool {
        if self.pending_space {
            return false;
        }
        matches!(
            self.spans.last(),
            Some(InlineSpan::Text { text, .. }) if text.bytes().last().is_some_and(|b| b.is_ascii_digit())
        )
    }

    fn push_swatch(&mut self, color: u32) {
        self.pending_space = false;
        self.spans.push(InlineSpan::Swatch { color });
        self.has_content = true;
    }

    fn push_badge(
        &mut self,
        text: String,
        bg: u32,
        color: Option<u32>,
        style: &OrigInlineStyle,
        box_ctx: BoxContext,
    ) {
        let safe_space_color = box_ctx.sender_fg.map(|fg| readable_on(box_ctx.bg, Some(fg)));
        self.emit_space(style, safe_space_color);
        self.spans.push(InlineSpan::Badge { text, bg, color });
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
                align: self.align,
                truncate: false,
                spans,
            });
        }
    }

    fn flush_truncated_paragraph(&mut self) {
        let mut spans = std::mem::take(&mut self.spans);
        self.pending_space = false;
        self.has_content = false;
        trim_spans(&mut spans);
        if spans_meaningful(&spans) {
            flatten_and_cap_truncated_spans(&mut spans);
            self.blocks.push(DocBlock::Paragraph {
                align: self.align,
                truncate: true,
                spans,
            });
        }
    }
}

fn align_of(node: &Node, styles: &[(String, String)]) -> Option<Align> {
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
    match raw.as_str() {
        "center" | "middle" | "-webkit-center" => Some(Align::Center),
        "right" | "end" => Some(Align::Right),
        "left" | "start" | "initial" => Some(Align::Left),
        _ => None,
    }
}

fn padding_of(styles: &[(String, String)]) -> u8 {
    if let Some(p) = style_prop(styles, "padding") {
        let first = p.split_whitespace().next().unwrap_or("");
        let v = parse_px_clamped(first, 32);
        if v > 0 {
            return v;
        }
    }
    for side in ["padding-top", "padding-left", "padding-right", "padding-bottom"] {
        if let Some(p) = style_prop(styles, side) {
            let v = parse_px_clamped(p, 32);
            if v > 0 {
                return v;
            }
        }
    }
    0
}

fn radius_of(styles: &[(String, String)]) -> u8 {
    style_prop(styles, "border-radius")
        .map(|v| {
            let first = v.split_whitespace().next().unwrap_or("");
            if first.ends_with('%') {
                32
            } else {
                parse_px_clamped(first, 32)
            }
        })
        .unwrap_or(0)
}

/// Detects a CTA link button (`<a role="button">`, painted `<a>`, BeeFree `<a><span>`, or painted cell).
fn extract_cta_button(node: &Node, box_ctx: BoxContext, base_url: Option<&str>) -> Option<DocBlock> {
    detect_cta_button(
        node,
        true,
        box_ctx.bg,
        box_ctx.sender_fg,
        box_ctx.align,
        base_url,
    )
}

fn is_story_row(row: &Node) -> bool {
    if row.name != "tr" {
        return false;
    }
    let mut stories = 0usize;
    for c in &row.children {
        if c.is_text() {
            continue;
        }
        if !matches!(c.name.as_str(), "td" | "th") {
            return false;
        }
        let text_len = c.plain_text_concat().trim().chars().count();
        let has_img = has_any_image(c, 0);
        let has_nested_table = has_nested_table(c, 0);
        if has_nested_table {
            return false;
        }
        if !has_img && text_len == 0 {
            continue;
        }
        if has_img && text_len <= STORY_TEXT_LIMIT {
            stories += 1;
        } else {
            return false;
        }
    }
    (2..=3).contains(&stories)
}

fn has_any_image(node: &Node, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    node.children.iter().any(|c| {
        (c.is_element() && c.name == "img" && !is_tracking_pixel(c))
            || (c.is_element() && has_any_image(c, depth + 1))
    })
}

fn has_nested_table(node: &Node, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    node.children.iter().any(|c| {
        c.is_element() && (c.name == "table" || has_nested_table(c, depth + 1))
    })
}

fn walk_original(
    node: &Node,
    out: &mut OrigBuilder,
    style: &OrigInlineStyle,
    box_ctx: BoxContext,
    ctx: &mut ReaderCtx<'_>,
    depth: usize,
) {
    if depth > MAX_DEPTH {
        return;
    }
    if node.is_text() {
        if !node.raw {
            out.push_text(&node.text, style, box_ctx);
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
                walk_original(child, out, style, box_ctx, ctx, depth + 1);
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

    // Check CTA button link or painted button box before general block handling.
    if style.link.is_none()
        && let Some(btn) = extract_cta_button(node, box_ctx, ctx.base_url.as_deref())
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
            let img_align = align_of(node, &styles).unwrap_or(box_ctx.align);
            if let Some(img) = resolve_image_node(node, style.link.clone(), img_align, ctx) {
                out.flush_paragraph();
                out.blocks.push(img);
            } else if !is_tracking_pixel(node) {
                let alt = source_space(&undrawn(node.attr("alt")));
                if !alt.trim().is_empty() {
                    out.push_text(alt.trim(), style, box_ctx);
                }
            }
        }
        "sup" => {
            let raw = source_space(&undrawn(&node.plain_text_concat()));
            let trimmed = raw.trim();
            // Render superscript price cents (e.g. `€14<sup>39</sup>`) cleanly as `€14.39` instead of `€1439`!
            if trimmed.len() == 2
                && trimmed.bytes().all(|b| b.is_ascii_digit())
                && out.ends_with_ascii_digit()
            {
                let mut next = style.clone();
                if let Some(c) = style_prop(&styles, "color").and_then(parse_css_color) {
                    next.color = Some(c);
                }
                out.push_text(&format!(".{trimmed}"), &next, box_ctx);
            } else {
                for c in &node.children {
                    walk_original(c, out, style, box_ctx, ctx, depth + 1);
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
            if let Some(c) = style_prop(&styles, "color").and_then(parse_css_color) {
                next.color = Some(c);
            }
            if is_bold_weight(&styles, 600) {
                next.bold = true;
            } else if style_prop(&styles, "font-weight")
                .is_some_and(|w| w.trim().eq_ignore_ascii_case("normal") || w.trim() == "400")
            {
                next.bold = false;
            }
            let is_block_link = style_prop(&styles, "display")
                .is_some_and(|d| d.trim().eq_ignore_ascii_case("block"));
            let trunc = is_single_line_ellipsis(&styles);
            if is_block_link || trunc {
                out.flush_paragraph();
                for c in &node.children {
                    walk_original(c, out, &next, box_ctx, ctx, depth + 1);
                }
                if trunc {
                    out.flush_truncated_paragraph();
                } else {
                    out.flush_paragraph();
                }
            } else {
                for c in &node.children {
                    walk_original(c, out, &next, box_ctx, ctx, depth + 1);
                }
            }
        }
        "b" | "strong" => {
            let mut next = style.clone();
            next.bold = true;
            for c in &node.children {
                walk_original(c, out, &next, box_ctx, ctx, depth + 1);
            }
        }
        "i" | "em" | "cite" => {
            let mut next = style.clone();
            next.italic = true;
            for c in &node.children {
                walk_original(c, out, &next, box_ctx, ctx, depth + 1);
            }
        }
        "u" | "ins" => {
            let mut next = style.clone();
            next.underline = true;
            for c in &node.children {
                walk_original(c, out, &next, box_ctx, ctx, depth + 1);
            }
        }
        "s" | "strike" | "del" => {
            let mut next = style.clone();
            next.strike = true;
            for c in &node.children {
                walk_original(c, out, &next, box_ctx, ctx, depth + 1);
            }
        }
        "code" | "kbd" | "samp" | "tt" => {
            let mut next = style.clone();
            next.code = true;
            for c in &node.children {
                walk_original(c, out, &next, box_ctx, ctx, depth + 1);
            }
        }
        "span" | "font" | "small" => {
            if let Some(swatch_color) = try_detect_inline_swatch(node, &styles, box_ctx) {
                out.push_swatch(swatch_color);
                return;
            }
            if style.link.is_none()
                && let Some((badge_text, badge_bg, badge_fg)) =
                    try_detect_inline_badge(node, &styles, box_ctx)
            {
                out.push_badge(badge_text, badge_bg, badge_fg, style, box_ctx);
                return;
            }
            let mut next = style.clone();
            if let Some(c) = style_prop(&styles, "color")
                .and_then(parse_css_color)
                .or_else(|| parse_css_color(node.attr("color")))
            {
                next.color = Some(c);
            }
            if is_bold_weight(&styles, 600) {
                next.bold = true;
            } else if style_prop(&styles, "font-weight")
                .is_some_and(|w| w.trim().eq_ignore_ascii_case("normal") || w.trim() == "400")
            {
                next.bold = false;
            }
            for c in &node.children {
                walk_original(c, out, &next, box_ctx, ctx, depth + 1);
            }
        }
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            out.flush_paragraph();
            let level = name.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
            let align = align_of(node, &styles).unwrap_or(box_ctx.align);
            let inner = build_orig_blocks(node, box_ctx, ctx, depth + 1);
            // Preserve logo-only headings (`<h1><a href="..."><img ...></a></h1>`) as native Image blocks
            // so column classifiers pin them to their natural logo width instead of stretching 50%.
            if inner.len() == 1 && matches!(&inner[0], DocBlock::Image { .. }) {
                out.blocks.extend(inner);
                return;
            }
            let spans = flatten_blocks_to_spans(inner);
            if !spans.is_empty() && spans_char_len(&spans) <= 180 {
                out.blocks.push(DocBlock::Heading {
                    level,
                    align,
                    spans,
                });
            }
        }
        "pre" => {
            out.flush_paragraph();
            let text = node.plain_text_concat();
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
            for c in &node.children {
                if c.is_element() && c.name == "li" {
                    let blocks = build_orig_blocks(c, box_ctx, ctx, depth + 1);
                    if !blocks.is_empty() {
                        items.push(blocks);
                    }
                }
            }
            if !items.is_empty() {
                out.blocks.push(DocBlock::List {
                    ordered: name == "ol",
                    items,
                });
            }
        }
        "table" => {
            out.flush_paragraph();
            // 1. HTML-table vertical bar charts (Sentry / Datadog / Stripe / analytics reports).
            if let Some(chart) = try_build_bar_chart_table(node, box_ctx) {
                out.blocks.push(chart);
                return;
            }
            // 2. HTML-table horizontal proportional breakdown / progress bars.
            if let Some(bar) = try_build_segmented_bar_table(node, box_ctx) {
                out.blocks.push(bar);
                return;
            }
            // 3. Data tables with headers keep tabular layout.
            if is_grid_table(node)
                && is_orig_data_table(node)
                && let Some(tbl) = build_orig_data_table(node, box_ctx, ctx, depth + 1)
            {
                out.blocks.push(tbl);
                return;
            }
            // Otherwise render layout table rows, preserving picture grids, story rows, step bars, and painted cards.
            let next_ctx = derive_box_context(node, &styles, box_ctx);
            let table_fixed_layout = style_prop(&styles, "table-layout")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("fixed"));
            let hide_outer_cell_borders = style_prop(&styles, "border-style")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("hidden"))
                && style_prop(&styles, "border-collapse")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("collapse"));
            let mut rows = Vec::new();
            collect_own_rows(node, &mut rows);
            let mut body_blocks = Vec::new();
            if has_horizontal_border(&styles, "border-top") {
                body_blocks.push(DocBlock::Rule);
            }
            for r in rows {
                let r_styles = declarations(r.attr("style"));
                if is_hidden(r, &r_styles) {
                    continue;
                }
                // Detect thin 1..2px full-width divider rows (e.g. `<td height="1" style="background:#D5D9D9">`).
                let own_cells: Vec<&Node> = r
                    .children
                    .iter()
                    .filter(|c| c.is_element() && matches!(c.name.as_str(), "td" | "th"))
                    .collect();
                if own_cells.len() == 1 {
                    let c0 = own_cells[0];
                    let c0_st = declarations(c0.attr("style"));
                    if is_thin_divider_box(c0, &c0_st)
                        && source_space(&undrawn(&c0.plain_text_concat())).trim().is_empty()
                        && !has_any_image(c0, 0)
                    {
                        body_blocks.push(DocBlock::Rule);
                        continue;
                    }
                }
                // Collapse compact inline link-bar rows (e.g. Amazon navbar `Your Orders | Your Account`)
                // into a single clean horizontal paragraph of clickable links!
                if let Some(link_para) =
                    try_build_inline_link_row(&own_cells, next_ctx, ctx.base_url.as_deref())
                {
                    body_blocks.push(link_para);
                    continue;
                }
                if is_picture_row(r)
                    || is_story_row(r)
                    || is_semantic_columns_row(r)
                    || is_fixed_or_card_deck_row(r, table_fixed_layout, next_ctx.bg)
                {
                    let mut cols = Vec::new();
                    for cell in &r.children {
                        if cell.is_element()
                            && matches!(cell.name.as_str(), "td" | "th")
                            && !is_furniture_cell(cell)
                        {
                            let c_styles = declarations(cell.attr("style"));
                            if is_hidden(cell, &c_styles) {
                                continue;
                            }
                            let c_ctx = derive_box_context(cell, &c_styles, next_ctx);
                            let mut cb = if let Some(btn) = extract_cta_button(cell, next_ctx, ctx.base_url.as_deref()) {
                                vec![btn]
                            } else {
                                build_orig_blocks(cell, c_ctx, ctx, depth + 2)
                            };
                            if align_of_node(cell, &c_styles) == Some(Align::Right) {
                                for b in &mut cb {
                                    if let DocBlock::Paragraph { align, .. } = b {
                                        *align = Align::Right;
                                    }
                                }
                            }
                            // A narrow width-pinned logo cell (`<td width="117px" style="text-align:right"><img width="117px">`)
                            // fills its own cell width on the left; keep Left alignment if columns ever stack.
                            if cb.len() == 1
                                && let Some(cell_w) = explicit_width_px(cell, &c_styles)
                                && let DocBlock::Image {
                                    width: Some(img_w),
                                    align,
                                    ..
                                } = &mut cb[0]
                                && cell_w <= img_w.saturating_add(16)
                            {
                                *align = Align::Left;
                            }
                            let skip_border_card = hide_outer_cell_borders
                                && background_of(cell, &c_styles)
                                    .filter(|&c| c != next_ctx.bg)
                                    .is_none();
                            if !skip_border_card {
                                wrap_card_if_painted(cell, &c_styles, next_ctx, &mut cb);
                            }
                            if !cb.is_empty() {
                                cols.push(cb);
                            }
                        }
                    }
                    if cols.len() >= 2 {
                        body_blocks.push(DocBlock::Columns { cols });
                        continue;
                    }
                }
                for cell in &r.children {
                    if cell.is_element() && matches!(cell.name.as_str(), "td" | "th") {
                        let c_styles = declarations(cell.attr("style"));
                        if is_hidden(cell, &c_styles) {
                            continue;
                        }
                        if is_thin_divider_box(cell, &c_styles)
                            && source_space(&undrawn(&cell.plain_text_concat())).trim().is_empty()
                            && !has_any_image(cell, 0)
                        {
                            body_blocks.push(DocBlock::Rule);
                            continue;
                        }
                        if has_horizontal_border(&c_styles, "border-top") {
                            body_blocks.push(DocBlock::Rule);
                        }
                        let mut cb = if let Some(btn) = extract_cta_button(cell, next_ctx, ctx.base_url.as_deref()) {
                            vec![btn]
                        } else {
                            let c_ctx = derive_box_context(cell, &c_styles, next_ctx);
                            let inner = build_orig_blocks(cell, c_ctx, ctx, depth + 2);
                            if let Some(level) = inferred_heading_level(&c_styles)
                                && inner.len() == 1
                                && let DocBlock::Paragraph { align, spans, .. } = &inner[0]
                                && spans_char_len(spans) <= 140
                            {
                                vec![DocBlock::Heading {
                                    level,
                                    align: *align,
                                    spans: spans.clone(),
                                }]
                            } else {
                                inner
                            }
                        };
                        let skip_border_card = hide_outer_cell_borders
                            && background_of(cell, &c_styles)
                                .filter(|&c| c != next_ctx.bg)
                                .is_none();
                        if !skip_border_card {
                            wrap_card_if_painted(cell, &c_styles, next_ctx, &mut cb);
                        }
                        body_blocks.extend(cb);
                        if has_horizontal_border(&c_styles, "border-bottom") {
                            body_blocks.push(DocBlock::Rule);
                        }
                    }
                }
            }
            if has_horizontal_border(&styles, "border-bottom") {
                body_blocks.push(DocBlock::Rule);
            }
            wrap_card_if_painted(node, &styles, box_ctx, &mut body_blocks);
            out.blocks.extend(body_blocks);
        }
        _ => {
            if is_quote_container(node) {
                out.flush_paragraph();
                let inner = build_orig_blocks(node, box_ctx, ctx, depth + 1);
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
                    "body"
                        | "div"
                        | "p"
                        | "section"
                        | "article"
                        | "aside"
                        | "header"
                        | "footer"
                        | "main"
                        | "nav"
                        | "center"
                        | "figure"
                        | "figcaption"
                        | "address"
                        | "details"
                        | "summary"
                );
            if is_block {
                out.flush_paragraph();
                if is_thin_divider_box(node, &styles)
                    && source_space(&undrawn(&node.plain_text_concat())).trim().is_empty()
                    && !has_any_image(node, 0)
                {
                    out.blocks.push(DocBlock::Rule);
                    return;
                }
                if has_horizontal_border(&styles, "border-top") {
                    out.blocks.push(DocBlock::Rule);
                }
                let next_ctx = derive_box_context(node, &styles, box_ctx);
                if is_flex_row(&styles) {
                    if let Some(bar) = try_build_flex_segmented_bar(node, next_ctx) {
                        out.blocks.push(bar);
                        if has_horizontal_border(&styles, "border-bottom") {
                            out.blocks.push(DocBlock::Rule);
                        }
                        return;
                    }
                    if let Some(mut cols_block) =
                        try_build_flex_row_columns(node, next_ctx, ctx, depth + 1)
                    {
                        wrap_card_if_painted(node, &styles, box_ctx, &mut cols_block);
                        out.blocks.extend(cols_block);
                        if has_horizontal_border(&styles, "border-bottom") {
                            out.blocks.push(DocBlock::Rule);
                        }
                        return;
                    }
                }
                if let Some(mut split_block) =
                    try_build_float_split_row(node, next_ctx, ctx, depth + 1)
                {
                    wrap_card_if_painted(node, &styles, box_ctx, &mut split_block);
                    out.blocks.extend(split_block);
                    if has_horizontal_border(&styles, "border-bottom") {
                        out.blocks.push(DocBlock::Rule);
                    }
                    return;
                }
                if style.link.is_none()
                    && let Some(level) = inferred_heading_level(&styles)
                {
                    let inner = build_orig_blocks(node, next_ctx, ctx, depth + 1);
                    if inner.len() == 1
                        && let DocBlock::Paragraph { align, spans, .. } = &inner[0]
                        && spans_char_len(spans) <= 120
                    {
                        out.blocks.push(DocBlock::Heading {
                            level,
                            align: *align,
                            spans: spans.clone(),
                        });
                        return;
                    }
                    out.blocks.extend(inner);
                    return;
                }
                let mut inner = build_orig_blocks(node, next_ctx, ctx, depth + 1);
                if is_single_line_ellipsis(&styles) {
                    for b in &mut inner {
                        if let DocBlock::Paragraph {
                            truncate, spans, ..
                        } = b
                        {
                            *truncate = true;
                            flatten_and_cap_truncated_spans(spans);
                        }
                    }
                }
                // Preserve empty rounded step/status indicator dots (e.g. Amazon Pending step circles
                // whose inner 1x1 `pixel.gif` spacer was stripped).
                if inner.is_empty()
                    && let Some(dot) = try_build_empty_badge_dot(node, &styles, box_ctx)
                {
                    out.blocks.push(dot);
                    return;
                }
                wrap_card_if_painted(node, &styles, box_ctx, &mut inner);
                out.blocks.extend(inner);
                if has_horizontal_border(&styles, "border-bottom") {
                    out.blocks.push(DocBlock::Rule);
                }
            } else {
                for c in &node.children {
                    walk_original(c, out, style, box_ctx, ctx, depth + 1);
                }
            }
        }
    }
}

fn derive_box_context(node: &Node, styles: &[(String, String)], outer: BoxContext) -> BoxContext {
    let own_bg = background_of(node, styles);
    let own_fg = style_prop(styles, "color")
        .and_then(parse_css_color)
        .or_else(|| parse_css_color(node.attr("color")));
    let css_align = style_prop(styles, "text-align").and_then(|v| {
        let lv = v.trim().to_ascii_lowercase();
        let lv = lv.strip_suffix("!important").unwrap_or(&lv).trim();
        match lv {
            "center" | "middle" | "-webkit-center" => Some(Align::Center),
            "right" | "end" => Some(Align::Right),
            "left" | "start" | "initial" => Some(Align::Left),
            _ => None,
        }
    });
    let attr_align = if node.name == "center" {
        Some(Align::Center)
    } else {
        let a = node.attr("align").trim().to_ascii_lowercase();
        match a.as_str() {
            "center" | "middle" => Some(Align::Center),
            "right" | "end" => Some(Align::Right),
            "left" | "start" => Some(Align::Left),
            _ => None,
        }
    };
    let is_table = node.name == "table";
    // Chrome/Omamail rule: an HTML `align="center"` attribute centers child tables,
    // while resetting text alignment inside that nested `<table>` back to `Left` unless CSS `text-align` is set.
    let (align, align_by_attr) = if let Some(ca) = css_align {
        (ca, false)
    } else if is_table {
        if outer.align_by_attr {
            (Align::Left, false)
        } else {
            (outer.align, false)
        }
    } else if let Some(aa) = attr_align {
        (aa, true)
    } else {
        (outer.align, outer.align_by_attr)
    };
    let bold = if is_bold_weight(styles, 600) {
        true
    } else if style_prop(styles, "font-weight")
        .is_some_and(|w| w.trim().eq_ignore_ascii_case("normal") || w.trim() == "400")
    {
        false
    } else {
        outer.bold
    };
    BoxContext {
        bg: own_bg.unwrap_or(outer.bg),
        has_bg: own_bg.is_some() || outer.has_bg,
        sender_fg: own_fg.or(outer.sender_fg),
        align,
        align_by_attr,
        bold,
    }
}

/// Renders a tiny empty rounded step-dot (e.g. Amazon's Pending step indicator whose `pixel.gif` was stripped).
fn try_build_empty_badge_dot(
    node: &Node,
    styles: &[(String, String)],
    outer: BoxContext,
) -> Option<DocBlock> {
    let bg = background_of(node, styles).filter(|&c| c != outer.bg)?;
    let rad = radius_of(styles);
    if rad < 8 {
        return None;
    }
    let has_stripped_spacer = node.children.iter().any(|c| {
        c.is_element()
            && c.name == "img"
            && is_tracking_pixel(c)
            && parse_image_dim_raw(c).is_some_and(|d| (10..=28).contains(&d))
    });
    let side = explicit_width_px(node, styles)
        .or_else(|| explicit_height_px(node, styles))
        .or_else(|| has_stripped_spacer.then_some(18))?;
    if !(10..=28).contains(&side) {
        return None;
    }
    Some(DocBlock::Card {
        bg: Some(bg),
        fg: None,
        border: None,
        padding_px: 0,
        radius_px: (side as u8).max(rad),
        max_width_px: Some(side),
        align: Align::Center,
        blocks: Vec::new(),
    })
}

fn parse_image_dim_raw(node: &Node) -> Option<u16> {
    node.attr("width")
        .trim()
        .trim_end_matches("px")
        .parse::<f64>()
        .ok()
        .or_else(|| {
            node.attr("height")
                .trim()
                .trim_end_matches("px")
                .parse::<f64>()
                .ok()
        })
        .map(|v| v.round().clamp(0.0, 200.0) as u16)
}

/// Collapses a horizontal navbar link row (`Your Orders | Your Account`) into one right/left aligned inline link paragraph.
fn try_build_inline_link_row(
    cells: &[&Node],
    box_ctx: BoxContext,
    base_url: Option<&str>,
) -> Option<DocBlock> {
    if !(2..=5).contains(&cells.len()) {
        return None;
    }
    let mut spans: Vec<InlineSpan> = Vec::new();
    let mut link_count = 0usize;
    for cell in cells {
        let st = declarations(cell.attr("style"));
        if is_hidden(cell, &st) {
            continue;
        }
        if has_any_image(cell, 0) {
            return None;
        }
        // Each cell must hold ONLY a single short text link (no nested tables or multiple paragraphs).
        let mut links = Vec::new();
        collect_direct_links(cell, &mut links, 0)?;
        if links.len() != 1 {
            return None;
        }
        let a = links[0];
        let label = source_space(&undrawn(&a.plain_text_concat())).trim().to_string();
        if label.is_empty() || label.chars().count() > 28 {
            return None;
        }
        let href = sanitize_href_with_base(a.attr("href"), base_url)?;
        let a_st = declarations(a.attr("style"));
        let bold = is_bold_weight(&a_st, 600)
            || a.children.iter().any(|c| c.is_element() && matches!(c.name.as_str(), "b" | "strong"));
        if link_count > 0 {
            spans.push(InlineSpan::plain("   "));
        }
        spans.push(InlineSpan::Text {
            text: label,
            bold,
            italic: false,
            underline: false,
            strike: false,
            code: false,
            color: Some(readable_on(
                box_ctx.bg,
                style_prop(&a_st, "color").and_then(parse_css_color).or(box_ctx.sender_fg),
            )),
            link: Some(href),
        });
        link_count += 1;
    }
    if link_count < 2 {
        return None;
    }
    Some(DocBlock::Paragraph {
        align: box_ctx.align,
        truncate: false,
        spans,
    })
}

fn collect_direct_links<'a>(node: &'a Node, out: &mut Vec<&'a Node>, depth: usize) -> Option<()> {
    if depth > 4 {
        return None;
    }
    for c in &node.children {
        if c.is_text() {
            if !source_space(&undrawn(&c.text)).trim().is_empty() {
                return None;
            }
            continue;
        }
        if is_dropped_reader(&c.name) {
            continue;
        }
        match c.name.as_str() {
            "a" => out.push(c),
            "span" | "strong" | "b" | "em" | "i" | "div" | "p" => {
                collect_direct_links(c, out, depth + 1)?;
            }
            _ => return None,
        }
    }
    Some(())
}

fn wrap_card_if_painted(
    node: &Node,
    styles: &[(String, String)],
    outer: BoxContext,
    blocks: &mut Vec<DocBlock>,
) {
    if blocks.is_empty() {
        return;
    }
    // Never turn tiny 1..6px decorative progress-bar strips into cards.
    if explicit_height_px(node, styles).is_some_and(|h| h <= 6) {
        return;
    }
    let bg = background_of(node, styles).filter(|&c| c != outer.bg);
    let border = border_color_of(node, styles);
    if bg.is_none() && border.is_none() {
        return;
    }
    // Avoid double-wrapping when the single child already paints its own background or button fill.
    if blocks.len() == 1
        && matches!(
            &blocks[0],
            DocBlock::Card { bg: Some(_), .. } | DocBlock::ButtonLink { bg: Some(_), .. }
        )
    {
        return;
    }
    let explicit_w = explicit_width_px(node, styles);
    let rad = radius_of(styles);
    let effective_bg = bg.unwrap_or(outer.bg);
    let sender_fg = style_prop(styles, "color")
        .and_then(parse_css_color)
        .or(outer.sender_fg);
    let fg = bg.map(|_| readable_on(effective_bg, sender_fg));

    // Compact icon/badge wrapper (e.g. Link 56x56 clock circle, Amazon 18x18 teal checkmark circle):
    // preserve exact compact width, zero forced padding, and centered placement instead of stretching full-width!
    let single_small_img_w = if blocks.len() == 1
        && let DocBlock::Image { width, height, .. } = &blocks[0]
        && width.is_some_and(|w| w <= 64)
        && height.is_none_or(|h| h <= 64)
    {
        *width
    } else {
        None
    };
    let is_compact_badge = single_small_img_w.is_some()
        && (explicit_w.is_some_and(|w| w <= 72) || rad >= 12);

    let (padding_px, max_width_px, align) = if is_compact_badge {
        let w = explicit_w.or(single_small_img_w).map(|v| v.clamp(16, 72));
        let pad = padding_of(styles).min(8);
        let img_align = match &blocks[0] {
            DocBlock::Image { align, .. } => *align,
            _ => Align::Center,
        };
        let al = align_of(node, styles)
            .or_else(|| (img_align != Align::Left).then_some(img_align))
            .unwrap_or(outer.align);
        (pad, w, al)
    } else {
        let pad = padding_of(styles).clamp(12, 24);
        let mw = explicit_w.filter(|&w| w >= 240);
        let al = align_of(node, styles).unwrap_or(outer.align);
        (pad, mw, al)
    };

    let mut inner = std::mem::take(blocks);
    cleanup_rules(&mut inner);
    if inner.is_empty() {
        return;
    }
    blocks.push(DocBlock::Card {
        bg,
        fg,
        border,
        padding_px,
        radius_px: rad,
        max_width_px,
        align,
        blocks: inner,
    });
}

fn is_orig_data_table(table: &Node) -> bool {
    let role = table.attr("role").trim().to_ascii_lowercase();
    if role == "presentation" || role == "none" {
        return false;
    }
    if table
        .children
        .iter()
        .any(|c| c.is_element() && matches!(c.name.as_str(), "thead" | "caption"))
    {
        return true;
    }
    let mut rows = Vec::new();
    collect_own_rows(table, &mut rows);
    rows.iter().any(|r| {
        r.children
            .iter()
            .any(|c| c.is_element() && c.name == "th")
    })
}

fn build_orig_data_table(
    table: &Node,
    box_ctx: BoxContext,
    ctx: &mut ReaderCtx<'_>,
    depth: usize,
) -> Option<DocBlock> {
    let mut raw_rows = Vec::new();
    collect_own_rows(table, &mut raw_rows);
    if raw_rows.is_empty() || raw_rows.len() > 40 {
        return None;
    }
    let mut headers: Vec<Vec<InlineSpan>> = Vec::new();
    let mut rows: Vec<Vec<Vec<InlineSpan>>> = Vec::new();
    let mut col_aligns: Vec<Option<Align>> = Vec::new();
    for (idx, r) in raw_rows.into_iter().enumerate() {
        let r_st = declarations(r.attr("style"));
        if is_hidden(r, &r_st) {
            continue;
        }
        let cells: Vec<&Node> = r
            .children
            .iter()
            .filter(|c| c.is_element() && matches!(c.name.as_str(), "td" | "th"))
            .collect();
        if cells.is_empty() || cells.len() > 8 {
            return None;
        }
        if col_aligns.len() < cells.len() {
            col_aligns.resize(cells.len(), None);
        }
        let is_hdr = idx == 0 && cells.iter().any(|c| c.name == "th");
        let mut built: Vec<Vec<InlineSpan>> = Vec::with_capacity(cells.len());
        for (ci, c) in cells.into_iter().enumerate() {
            let c_st = declarations(c.attr("style"));
            if col_aligns[ci].is_none()
                && let Some(al) = align_of_node(c, &c_st)
            {
                col_aligns[ci] = Some(al);
            }
            let c_ctx = derive_box_context(c, &c_st, box_ctx);
            built.push(flatten_blocks_to_spans(build_orig_blocks(
                c,
                c_ctx,
                ctx,
                depth + 1,
            )));
        }
        if is_hdr {
            headers = built;
        } else {
            rows.push(built);
        }
    }
    if headers.is_empty() && rows.is_empty() {
        return None;
    }
    // Prune completely empty columns (neither header nor any row has text, image, swatch, or badge).
    let max_cols = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    let mut aligns: Vec<Align> = col_aligns
        .into_iter()
        .map(|a| a.unwrap_or(Align::Left))
        .collect();
    aligns.resize(max_cols, Align::Left);
    for col in (0..max_cols).rev() {
        let hdr_empty = headers.get(col).is_none_or(|c| !spans_meaningful(c));
        let body_empty = rows
            .iter()
            .all(|r| r.get(col).is_none_or(|c| !spans_meaningful(c)));
        if hdr_empty && body_empty {
            if col < headers.len() {
                headers.remove(col);
            }
            for r in &mut rows {
                if col < r.len() {
                    r.remove(col);
                }
            }
            if col < aligns.len() {
                aligns.remove(col);
            }
        }
    }
    // Center standalone swatch columns cleanly.
    for (col, align_slot) in aligns.iter_mut().enumerate() {
        let hdr_empty = headers.get(col).is_none_or(|c| c.is_empty());
        let all_swatches = !rows.is_empty()
            && rows.iter().all(|r| {
                r.get(col).is_some_and(|c| {
                    c.len() == 1 && matches!(&c[0], InlineSpan::Swatch { .. })
                })
            });
        if hdr_empty && all_swatches {
            *align_slot = Align::Center;
        }
    }
    if headers.is_empty() && rows.iter().all(Vec::is_empty) {
        return None;
    }
    Some(DocBlock::Table {
        headers,
        rows,
        col_aligns: aligns,
    })
}

/// Detects an inline painted color swatch (`<span style="display:inline-block;width:14px;height:14px;background:#EDCA60"></span>`
/// or `<span style="background:#7553FF;display:inline-block;width:1em;height:1em">&nbsp;</span>`).
fn try_detect_inline_swatch(
    node: &Node,
    styles: &[(String, String)],
    outer: BoxContext,
) -> Option<u32> {
    let is_inline_box = style_prop(styles, "display").is_some_and(|d| {
        let ld = d.trim().to_ascii_lowercase();
        ld.starts_with("inline-block") || ld.starts_with("inline-flex")
    });
    if !is_inline_box {
        return None;
    }
    let bg = background_of(node, styles).filter(|&c| c != outer.bg)?;
    parse_small_box_dim_px(styles, "width")?;
    parse_small_box_dim_px(styles, "height")?;
    if has_any_image(node, 0) {
        return None;
    }
    if !source_space(&undrawn(&node.plain_text_concat()))
        .trim()
        .is_empty()
    {
        return None;
    }
    Some(bg)
}

/// Detects an inline painted status/delta pill badge (e.g. `↑ 144%`, `Ongoing`, `Escalating`).
fn try_detect_inline_badge(
    node: &Node,
    styles: &[(String, String)],
    outer: BoxContext,
) -> Option<(String, u32, Option<u32>)> {
    let bg = background_of(node, styles).filter(|&c| c != outer.bg)?;
    let has_pill_cue = radius_of(styles) > 0
        || padding_of(styles) > 0
        || style_prop(styles, "display").is_some_and(|d| {
            let ld = d.trim().to_ascii_lowercase();
            ld.starts_with("inline-block") || ld.starts_with("inline-flex")
        })
        || style_prop(styles, "white-space")
            .is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("nowrap"));
    if !has_pill_cue || has_any_image(node, 0) {
        return None;
    }
    if node.children.iter().any(|c| {
        c.is_element() && matches!(c.name.as_str(), "a" | "table" | "div" | "p" | "ul" | "ol")
    }) {
        return None;
    }
    let text = source_space(&undrawn(&node.plain_text_concat()))
        .trim()
        .to_string();
    let chars = text.chars().count();
    if chars == 0 || chars > 36 {
        return None;
    }
    let own_fg = style_prop(styles, "color")
        .and_then(parse_css_color)
        .or_else(|| parse_css_color(node.attr("color")))
        .or(outer.sender_fg);
    let safe_fg = Some(readable_on(bg, own_fg));
    Some((text, bg, safe_fg))
}

/// Collapses line breaks in single-line truncated paragraphs and bounds pathological multi-KB dumps
/// while keeping plenty of characters for responsive pixel-exact ellipsis in GPUI/Compose.
fn flatten_and_cap_truncated_spans(spans: &mut Vec<InlineSpan>) {
    const MAX_TRUNCATED_CHARS: usize = 320;
    let mut out = Vec::with_capacity(spans.len());
    let mut count = 0usize;
    for s in spans.drain(..) {
        if count >= MAX_TRUNCATED_CHARS {
            break;
        }
        match s {
            InlineSpan::LineBreak => {
                if let Some(InlineSpan::Text { text, .. }) = out.last_mut()
                    && !text.ends_with(' ')
                {
                    text.push(' ');
                    count += 1;
                }
            }
            InlineSpan::Text {
                text,
                bold,
                italic,
                underline,
                strike,
                code,
                color,
                link,
            } => {
                let clean = text.replace(['\r', '\n'], " ");
                let rem = MAX_TRUNCATED_CHARS.saturating_sub(count);
                let taken: String = clean.chars().take(rem).collect();
                let n = taken.chars().count();
                if n > 0 {
                    count += n;
                    out.push(InlineSpan::Text {
                        text: taken,
                        bold,
                        italic,
                        underline,
                        strike,
                        code,
                        color,
                        link,
                    });
                }
            }
            other => {
                count += 2;
                out.push(other);
            }
        }
    }
    *spans = out;
}

/// Extracts vertical colored bar segments from a single bar-chart `<td>` column.
/// Returns `(segments, container_height_px, from_nested_bar)`.
fn extract_bar_cell_segments(cell: &Node, outer_bg: u32) -> Option<(Vec<BarSegment>, Option<u16>, bool)> {
    if has_any_image(cell, 0) {
        return None;
    }
    if !source_space(&undrawn(&cell.plain_text_concat()))
        .trim()
        .is_empty()
    {
        return None;
    }
    let cell_st = declarations(cell.attr("style"));
    let container_h = explicit_height_px(cell, &cell_st);
    let mut segs: Vec<BarSegment> = Vec::new();

    // Case A: nested `<table class="bar"><tr><td height="110" style="background:#7553FF">&nbsp;</td></tr>...</table>`
    if let Some(inner_tbl) = cell
        .children
        .iter()
        .find(|c| c.is_element() && c.name == "table")
    {
        let mut inner_rows = Vec::new();
        collect_own_rows(inner_tbl, &mut inner_rows);
        for ir in inner_rows {
            let ir_st = declarations(ir.attr("style"));
            if is_explicitly_hidden_box(ir, &ir_st) {
                continue;
            }
            let tds: Vec<&Node> = ir
                .children
                .iter()
                .filter(|c| c.is_element() && matches!(c.name.as_str(), "td" | "th"))
                .collect();
            if tds.len() != 1 {
                return None;
            }
            let td = tds[0];
            let td_st = declarations(td.attr("style"));
            if is_explicitly_hidden_box(td, &td_st) {
                continue;
            }
            if let Some(bg) = background_of(td, &td_st).filter(|&c| c != outer_bg)
                && let Some(h) = explicit_height_px(td, &td_st)
                && h > 0
            {
                segs.push(BarSegment { value: h, color: bg });
            }
        }
        return Some((segs, container_h, true));
    }

    // Case B: child `<div>` bars with explicit height + background-color
    let child_divs: Vec<&Node> = cell
        .children
        .iter()
        .filter(|c| c.is_element() && c.name == "div")
        .collect();
    if !child_divs.is_empty() {
        for d in child_divs {
            let d_st = declarations(d.attr("style"));
            if is_explicitly_hidden_box(d, &d_st) {
                continue;
            }
            if let Some(bg) = background_of(d, &d_st).filter(|&c| c != outer_bg)
                && let Some(h) = explicit_height_px(d, &d_st)
                && h > 0
            {
                segs.push(BarSegment { value: h, color: bg });
            }
        }
        return Some((segs, container_h, true));
    }

    // Case C: direct painted height on the bar cell itself
    if let Some(bg) = background_of(cell, &cell_st).filter(|&c| c != outer_bg)
        && let Some(h) = container_h
        && h >= 4
    {
        segs.push(BarSegment { value: h, color: bg });
    }
    Some((segs, container_h, false))
}

/// Detects an HTML-table vertical bar chart (bar row + optional 1-2px axis row + optional N-cell label row).
fn try_build_bar_chart_table(table: &Node, box_ctx: BoxContext) -> Option<DocBlock> {
    let mut rows = Vec::new();
    collect_own_rows(table, &mut rows);
    let visible_rows: Vec<&Node> = rows
        .into_iter()
        .filter(|r| !is_explicitly_hidden_box(r, &declarations(r.attr("style"))))
        .collect();
    if visible_rows.is_empty() || visible_rows.len() > 3 {
        return None;
    }
    let bar_cells: Vec<&Node> = visible_rows[0]
        .children
        .iter()
        .filter(|c| c.is_element() && matches!(c.name.as_str(), "td" | "th"))
        .collect();
    if !(2..=31).contains(&bar_cells.len()) {
        return None;
    }
    let n_bars = bar_cells.len();
    let mut columns: Vec<BarChartColumn> = Vec::with_capacity(n_bars);
    let mut non_empty_bars = 0usize;
    let mut max_bar_h = 0u16;
    let mut min_bar_h = u16::MAX;
    let mut max_container_h = 0u16;
    let mut any_nested_bar = false;
    for cell in &bar_cells {
        let c_st = declarations(cell.attr("style"));
        if is_explicitly_hidden_box(cell, &c_st) {
            return None;
        }
        let (segs, ch, from_nested) = extract_bar_cell_segments(cell, box_ctx.bg)?;
        any_nested_bar |= from_nested;
        let total: u16 = segs.iter().map(|s| s.value).fold(0u16, u16::saturating_add);
        if total > 0 {
            non_empty_bars += 1;
            max_bar_h = max_bar_h.max(total);
            min_bar_h = min_bar_h.min(total);
        }
        if let Some(h) = ch {
            max_container_h = max_container_h.max(h);
        }
        columns.push(BarChartColumn {
            label: String::new(),
            segments: segs,
        });
    }
    if non_empty_bars == 0 || max_bar_h < 6 {
        return None;
    }
    // Single bar charts need at least 2 painted bars unless there are >= 3 columns (e.g. sparse weekly graph).
    if non_empty_bars < 2 && n_bars < 3 {
        return None;
    }

    let mut row_idx = 1usize;
    let mut has_axis_or_labels = false;
    // Optional axis divider row (`<td colspan="N" height="1" style="background-color:...">`)
    if row_idx < visible_rows.len() {
        let cells: Vec<&Node> = visible_rows[row_idx]
            .children
            .iter()
            .filter(|c| c.is_element() && matches!(c.name.as_str(), "td" | "th"))
            .collect();
        if cells.len() == 1 {
            let c0 = cells[0];
            let c0_st = declarations(c0.attr("style"));
            if is_thin_divider_box(c0, &c0_st)
                && source_space(&undrawn(&c0.plain_text_concat()))
                    .trim()
                    .is_empty()
                && !has_any_image(c0, 0)
            {
                row_idx += 1;
                has_axis_or_labels = true;
            }
        }
    }
    // Optional N-cell axis label row (`S S M T W T F`, `Mon Tue ...`, etc.)
    if row_idx < visible_rows.len() {
        let label_cells: Vec<&Node> = visible_rows[row_idx]
            .children
            .iter()
            .filter(|c| c.is_element() && matches!(c.name.as_str(), "td" | "th"))
            .collect();
        if label_cells.len() != n_bars {
            return None;
        }
        for (col, lc) in columns.iter_mut().zip(label_cells.iter()) {
            if has_any_image(lc, 0) || has_nested_table(lc, 0) {
                return None;
            }
            let lbl = source_space(&undrawn(&lc.plain_text_concat()))
                .trim()
                .to_string();
            if lbl.chars().count() > 14 {
                return None;
            }
            col.label = lbl;
        }
        row_idx += 1;
        has_axis_or_labels = true;
    }
    if row_idx != visible_rows.len() {
        return None;
    }
    // Reject 1-row uniform-height decorative color stripes (e.g. Galaxus 12px brand ribbon):
    // a genuine vertical bar chart has nested bar wrappers, an axis/label row, or tall varying bars.
    let has_varying_heights = min_bar_h < max_bar_h || non_empty_bars < n_bars;
    if !any_nested_bar && !has_axis_or_labels && !(max_bar_h >= 24 && has_varying_heights) {
        return None;
    }
    let max_height_px = max_container_h.max(max_bar_h).clamp(48, 160);
    Some(DocBlock::BarChart {
        bars: columns,
        max_height_px,
    })
}

/// Detects a 1-row HTML-table horizontal proportional segmented/stacked bar
/// (e.g. `<td width="29%" style="background:#EDCA60">&nbsp;</td>...`).
fn try_build_segmented_bar_table(table: &Node, box_ctx: BoxContext) -> Option<DocBlock> {
    let mut rows = Vec::new();
    collect_own_rows(table, &mut rows);
    let visible_rows: Vec<&Node> = rows
        .into_iter()
        .filter(|r| !is_explicitly_hidden_box(r, &declarations(r.attr("style"))))
        .collect();
    if visible_rows.len() != 1 {
        return None;
    }
    let cells: Vec<&Node> = visible_rows[0]
        .children
        .iter()
        .filter(|c| c.is_element() && matches!(c.name.as_str(), "td" | "th"))
        .collect();
    if !(2..=12).contains(&cells.len()) {
        return None;
    }
    let mut segments = Vec::new();
    let mut painted_pct_cells = 0usize;
    let mut total_pct = 0.0f32;
    let mut height_hint: Option<u16> = explicit_height_px(table, &declarations(table.attr("style")));
    for cell in &cells {
        let st = declarations(cell.attr("style"));
        if is_explicitly_hidden_box(cell, &st) {
            continue;
        }
        if has_any_image(cell, 0)
            || !source_space(&undrawn(&cell.plain_text_concat()))
                .trim()
                .is_empty()
        {
            return None;
        }
        let pct = parse_percent_width(cell, &st)?;
        let bg = background_of(cell, &st).filter(|&c| c != box_ctx.bg)?;
        painted_pct_cells += 1;
        total_pct += pct;
        if height_hint.is_none() {
            height_hint = explicit_height_px(cell, &st);
        }
        let val = (pct * 10.0).round().clamp(0.0, 1000.0) as u16;
        if val > 0 {
            segments.push(BarSegment {
                value: val,
                color: bg,
            });
        }
    }
    if painted_pct_cells < 2 || segments.is_empty() || !(50.0..=105.0).contains(&total_pct) {
        return None;
    }
    let height_px = height_hint.map(|h| h.clamp(6, 20) as u8).unwrap_or(12);
    Some(DocBlock::SegmentedBar {
        segments,
        height_px,
    })
}

/// Detects a horizontal segmented bar built from `display: flex` with `%`-width empty painted `<div>`s.
fn try_build_flex_segmented_bar(node: &Node, box_ctx: BoxContext) -> Option<DocBlock> {
    let items: Vec<&Node> = node
        .children
        .iter()
        .filter(|c| c.is_element() && !is_dropped_reader(&c.name))
        .collect();
    if !(2..=12).contains(&items.len()) {
        return None;
    }
    let mut segments = Vec::new();
    let mut painted_pct_items = 0usize;
    let mut total_pct = 0.0f32;
    let mut height_hint = explicit_height_px(node, &declarations(node.attr("style")));
    for it in &items {
        let st = declarations(it.attr("style"));
        if is_explicitly_hidden_box(it, &st) {
            continue;
        }
        if has_any_image(it, 0)
            || !source_space(&undrawn(&it.plain_text_concat()))
                .trim()
                .is_empty()
        {
            return None;
        }
        let pct = parse_percent_width(it, &st)?;
        let bg = background_of(it, &st).filter(|&c| c != box_ctx.bg)?;
        painted_pct_items += 1;
        total_pct += pct;
        if height_hint.is_none() {
            height_hint = explicit_height_px(it, &st);
        }
        let val = (pct * 10.0).round().clamp(0.0, 1000.0) as u16;
        if val > 0 {
            segments.push(BarSegment {
                value: val,
                color: bg,
            });
        }
    }
    if painted_pct_items < 2 || segments.is_empty() || !(50.0..=105.0).contains(&total_pct) {
        return None;
    }
    let height_px = height_hint.map(|h| h.clamp(6, 20) as u8).unwrap_or(12);
    Some(DocBlock::SegmentedBar {
        segments,
        height_px,
    })
}

/// Detects a 2–3 column card/metric deck row inside a `table-layout: fixed` table or where
/// every contentful cell carries a border/card fill (e.g. side-by-side KPI/chart decks).
fn is_fixed_or_card_deck_row(row: &Node, table_fixed_layout: bool, outer_bg: u32) -> bool {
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
    if !(2..=3).contains(&cells.len()) {
        return false;
    }
    let text_ok = cells.iter().all(|c| {
        source_space(&undrawn(&c.plain_text_concat()))
            .trim()
            .chars()
            .count()
            <= 480
    });
    if !text_ok {
        return false;
    }
    if table_fixed_layout {
        return true;
    }
    cells.iter().all(|c| {
        let st = declarations(c.attr("style"));
        border_color_of(c, &st).is_some()
            || background_of(c, &st).is_some_and(|bg| bg != outer_bg)
    })
}

/// Converts a CSS horizontal flex container (`display: flex; flex-direction: row`) with 2–4
/// element children into a native `DocBlock::Columns` row, preserving `margin-left: auto` alignment
/// and inline badge children (`<span>`).
fn try_build_flex_row_columns(
    node: &Node,
    box_ctx: BoxContext,
    ctx: &mut ReaderCtx<'_>,
    depth: usize,
) -> Option<Vec<DocBlock>> {
    let mut child_els: Vec<&Node> = Vec::new();
    for c in &node.children {
        if c.is_text() {
            if !c.raw && !source_space(&undrawn(&c.text)).trim().is_empty() {
                return None;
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
        child_els.push(c);
    }
    if !(2..=4).contains(&child_els.len()) {
        return None;
    }
    let base = OrigInlineStyle {
        bold: box_ctx.bold,
        ..OrigInlineStyle::default()
    };
    let mut cols: Vec<Vec<DocBlock>> = Vec::with_capacity(child_els.len());
    let last_idx = child_els.len() - 1;
    for (idx, child) in child_els.into_iter().enumerate() {
        let c_st = declarations(child.attr("style"));
        let push_right = (idx == last_idx && has_margin_left_auto(&c_st))
            || align_of(child, &c_st) == Some(Align::Right);
        let col_align = if push_right {
            Align::Right
        } else {
            align_of(child, &c_st).unwrap_or(box_ctx.align)
        };
        let mut col_ctx = box_ctx;
        if push_right {
            col_ctx.align = Align::Right;
            col_ctx.align_by_attr = false;
        }
        let mut col_out = OrigBuilder::new(col_align);
        walk_original(child, &mut col_out, &base, col_ctx, ctx, depth + 1);
        col_out.flush_paragraph();
        if push_right {
            for b in &mut col_out.blocks {
                if let DocBlock::Paragraph { align, .. } | DocBlock::Heading { align, .. } = b {
                    *align = Align::Right;
                }
            }
        }
        if !col_out.blocks.is_empty() {
            cols.push(col_out.blocks);
        }
    }
    if cols.len() >= 2 {
        Some(vec![DocBlock::Columns { cols }])
    } else {
        None
    }
}

/// Converts a compact container with a `float: right` child and non-floated sibling(s)
/// (e.g. `<div class="footer"><a style="float:right">Home</a><a>Notification Settings</a></div>`)
/// into a clean 2-column left/right `DocBlock::Columns` row in visual left-to-right order.
fn try_build_float_split_row(
    node: &Node,
    box_ctx: BoxContext,
    ctx: &mut ReaderCtx<'_>,
    depth: usize,
) -> Option<Vec<DocBlock>> {
    let mut left_nodes: Vec<&Node> = Vec::new();
    let mut right_nodes: Vec<&Node> = Vec::new();
    let mut total_chars = 0usize;
    for c in &node.children {
        if c.is_text() {
            if !c.raw && !source_space(&undrawn(&c.text)).trim().is_empty() {
                return None;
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
        total_chars += source_space(&undrawn(&c.plain_text_concat()))
            .trim()
            .chars()
            .count();
        if total_chars > 140 {
            return None;
        }
        if css_float(&st) == Some("right") {
            right_nodes.push(c);
        } else {
            left_nodes.push(c);
        }
    }
    if left_nodes.is_empty() || right_nodes.is_empty() {
        return None;
    }
    let base = OrigInlineStyle {
        bold: box_ctx.bold,
        ..OrigInlineStyle::default()
    };
    let mut left_out = OrigBuilder::new(Align::Left);
    let mut left_ctx = box_ctx;
    left_ctx.align = Align::Left;
    for n in left_nodes {
        walk_original(n, &mut left_out, &base, left_ctx, ctx, depth + 1);
    }
    left_out.flush_paragraph();

    let mut right_out = OrigBuilder::new(Align::Right);
    let mut right_ctx = box_ctx;
    right_ctx.align = Align::Right;
    for n in right_nodes {
        walk_original(n, &mut right_out, &base, right_ctx, ctx, depth + 1);
    }
    right_out.flush_paragraph();
    for b in &mut right_out.blocks {
        if let DocBlock::Paragraph { align, .. } | DocBlock::Heading { align, .. } = b {
            *align = Align::Right;
        }
    }

    if left_out.blocks.is_empty() || right_out.blocks.is_empty() {
        return None;
    }
    Some(vec![DocBlock::Columns {
        cols: vec![left_out.blocks, right_out.blocks],
    }])
}

fn build_orig_blocks(
    node: &Node,
    box_ctx: BoxContext,
    ctx: &mut ReaderCtx<'_>,
    depth: usize,
) -> Vec<DocBlock> {
    if node.is_element() && is_hidden(node, &declarations(node.attr("style"))) {
        return Vec::new();
    }
    let mut out = OrigBuilder::new(box_ctx.align);
    let base = OrigInlineStyle {
        bold: box_ctx.bold,
        ..OrigInlineStyle::default()
    };

    // Group consecutive MJML / inline-block multi-column sibling `<div>`s (e.g. Amazon `mj-column-per-25` + `mj-column-per-75`)
    // into a horizontal `DocBlock::Columns` row!
    let children = &node.children;
    let mut i = 0usize;
    while i < children.len() {
        let c = &children[i];
        if c.is_element() && !is_dropped_reader(&c.name) {
            let st = declarations(c.attr("style"));
            if !is_hidden(c, &st) && is_mjml_or_inline_column(c, &st) {
                let mut col_nodes: Vec<(&Node, Vec<(String, String)>)> = vec![(c, st)];
                let mut j = i + 1;
                while j < children.len() {
                    let cj = &children[j];
                    if cj.is_text() {
                        if cj.raw || source_space(&undrawn(&cj.text)).trim().is_empty() {
                            j += 1;
                            continue;
                        }
                        break;
                    }
                    if is_dropped_reader(&cj.name) {
                        j += 1;
                        continue;
                    }
                    let sj = declarations(cj.attr("style"));
                    if is_hidden(cj, &sj) {
                        j += 1;
                        continue;
                    }
                    if is_mjml_or_inline_column(cj, &sj) && col_nodes.len() < 4 {
                        col_nodes.push((cj, sj));
                        j += 1;
                    } else {
                        break;
                    }
                }
                if col_nodes.len() >= 2 {
                    out.flush_paragraph();
                    let mut cols = Vec::new();
                    for (cn, cs) in col_nodes {
                        let c_ctx = derive_box_context(cn, &cs, box_ctx);
                        let mut cb = build_orig_blocks(cn, c_ctx, ctx, depth + 1);
                        wrap_card_if_painted(cn, &cs, box_ctx, &mut cb);
                        if !cb.is_empty() {
                            cols.push(cb);
                        }
                    }
                    if cols.len() >= 2 {
                        out.blocks.push(DocBlock::Columns { cols });
                    } else if let Some(only) = cols.into_iter().next() {
                        out.blocks.extend(only);
                    }
                    i = j;
                    continue;
                }
            }
        }
        walk_original(c, &mut out, &base, box_ctx, ctx, depth);
        i += 1;
    }
    out.flush_paragraph();
    out.blocks
}

fn cleanup_rules(blocks: &mut Vec<DocBlock>) {
    let mut cleaned: Vec<DocBlock> = Vec::with_capacity(blocks.len());
    for b in blocks.drain(..) {
        if matches!(b, DocBlock::Rule) && (cleaned.is_empty() || matches!(cleaned.last(), Some(DocBlock::Rule))) {
            continue;
        }
        cleaned.push(b);
    }
    while matches!(cleaned.last(), Some(DocBlock::Rule)) {
        cleaned.pop();
    }
    // Group consecutive tiny square icons (2..=6 social/footer icons like 32x32 YouTube/Facebook/Instagram)
    // into a single horizontal `DocBlock::Columns` strip instead of stacking them vertically.
    let is_tiny_icon = |b: &DocBlock| {
        matches!(
            b,
            DocBlock::Image {
                width: Some(w),
                height: Some(h),
                ..
            } if *w <= 48 && *h <= 48
        ) || matches!(
            b,
            DocBlock::Image {
                width: Some(w),
                height: None,
                ..
            } if *w <= 44
        )
    };
    let mut grouped: Vec<DocBlock> = Vec::with_capacity(cleaned.len());
    let mut i = 0usize;
    while i < cleaned.len() {
        if is_tiny_icon(&cleaned[i]) {
            let mut j = i + 1;
            while j < cleaned.len() && j - i < 6 && is_tiny_icon(&cleaned[j]) {
                j += 1;
            }
            if j - i >= 2 {
                let cols: Vec<Vec<DocBlock>> = cleaned[i..j]
                    .iter()
                    .cloned()
                    .map(|img| vec![img])
                    .collect();
                grouped.push(DocBlock::Columns { cols });
                i = j;
                continue;
            }
        }
        grouped.push(cleaned[i].clone());
        i += 1;
    }
    *blocks = grouped;
}

/// Projects a parsed DOM into an Omamail-style native Original View `RichDoc`,
/// automatically falling back to Reader View when markup exceeds complexity bounds.
pub fn build_original_doc(root: &Node, resolver: &ImageResolver) -> PreparedDoc {
    build_original_doc_with_options(root, resolver, &HtmlOptions::default())
}

/// Projects a parsed DOM into Original View with explicit [`HtmlOptions`] (`base_url`, `allow_media`).
pub fn build_original_doc_with_options(
    root: &Node,
    resolver: &ImageResolver,
    opts: &HtmlOptions,
) -> PreparedDoc {
    if is_too_heavy(root) {
        let mut fallback = build_reader_doc_with_options(root, resolver, opts);
        fallback.doc.fallback_note =
            Some("Simplified for speed · Press O to open in browser".into());
        return fallback;
    }
    let mut ctx = ReaderCtx::new_with_options(resolver, opts);
    let mut blocks = build_orig_blocks(root, BoxContext::default(), &mut ctx, 0);
    cleanup_rules(&mut blocks);
    if blocks.is_empty() {
        return build_reader_doc_with_options(root, resolver, opts);
    }
    PreparedDoc {
        doc: RichDoc {
            mode: DocMode::Original,
            fallback_note: None,
            blocks,
        },
        remote_image_urls: ctx.remote_urls,
        inline_data_uris: ctx.inline_data_uris,
    }
}
