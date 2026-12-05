//! Omamail-inspired Original View builder: preserves sender cards/fills, CTA buttons,
//! 2–3 column newsletter story rows & picture grids, alignment, and WCAG >= 3.0:1
//! contrast-checked colors — natively in `RichDoc` with zero WebView.

use superapp_core::ui::{Align, DocBlock, DocMode, InlineSpan, RichDoc};

use super::policy::{
    background_of, border_color_of, declarations, explicit_height_px, explicit_width_px,
    has_horizontal_border, is_bold_weight, is_hidden, is_mjml_or_inline_column,
    is_thin_divider_box, is_tracking_pixel, parse_css_color, parse_px_clamped, readable_on,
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
        if cleaned.starts_with(' ') && self.has_content {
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

    fn flush_paragraph(&mut self) {
        let mut spans = std::mem::take(&mut self.spans);
        self.pending_space = false;
        self.has_content = false;
        trim_spans(&mut spans);
        if spans_meaningful(&spans) {
            self.blocks.push(DocBlock::Paragraph {
                align: self.align,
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
            for c in &node.children {
                walk_original(c, out, &next, box_ctx, ctx, depth + 1);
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
            let mut next = style.clone();
            if let Some(c) = style_prop(&styles, "color")
                .and_then(parse_css_color)
                .or_else(|| parse_css_color(node.attr("color")))
            {
                next.color = Some(c);
            }
            if let Some(fw) = style_prop(&styles, "font-weight")
                && (fw.eq_ignore_ascii_case("bold")
                    || fw.parse::<u16>().is_ok_and(|w| w >= 600))
            {
                next.bold = true;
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
            // Data tables with headers keep tabular layout.
            if is_grid_table(node)
                && is_orig_data_table(node)
                && let Some(tbl) = build_orig_data_table(node, box_ctx, ctx, depth + 1)
            {
                out.blocks.push(tbl);
                return;
            }
            // Otherwise render layout table rows, preserving picture grids, story rows, step bars, and painted cards.
            let next_ctx = derive_box_context(node, &styles, box_ctx);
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
                if is_picture_row(r) || is_story_row(r) || is_semantic_columns_row(r) {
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
                            wrap_card_if_painted(cell, &c_styles, next_ctx, &mut cb);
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
                                && let DocBlock::Paragraph { align, spans } = &inner[0]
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
                        wrap_card_if_painted(cell, &c_styles, next_ctx, &mut cb);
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
                if style.link.is_none()
                    && let Some(level) = inferred_heading_level(&styles)
                {
                    let inner = build_orig_blocks(node, next_ctx, ctx, depth + 1);
                    if inner.len() == 1
                        && let DocBlock::Paragraph { align, spans } = &inner[0]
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
    let mut headers = Vec::new();
    let mut rows = Vec::new();
    for (idx, r) in raw_rows.into_iter().enumerate() {
        let cells: Vec<&Node> = r
            .children
            .iter()
            .filter(|c| c.is_element() && matches!(c.name.as_str(), "td" | "th"))
            .collect();
        if cells.is_empty() || cells.len() > 8 {
            return None;
        }
        let is_hdr = idx == 0 && cells.iter().any(|c| c.name == "th");
        let built: Vec<Vec<InlineSpan>> = cells
            .into_iter()
            .map(|c| flatten_blocks_to_spans(build_orig_blocks(c, box_ctx, ctx, depth + 1)))
            .collect();
        if is_hdr {
            headers = built;
        } else {
            rows.push(built);
        }
    }
    if headers.is_empty() && rows.is_empty() {
        return None;
    }
    Some(DocBlock::Table { headers, rows })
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
