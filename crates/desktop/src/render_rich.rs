//! Native GPUI Metal renderers for `Brick::RichDocument`, `Brick::Form`,
//! and received message attachment chips — 100% native GPU surfaces, zero WebView.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AnyElement, FontStyle, FontWeight, HighlightStyle, Hsla, MouseButton, ObjectFit, SharedString,
    StrikethroughStyle, UnderlineStyle, canvas, div, img, prelude::*, px, relative, rgb,
};
use superapp_core::{
    Align, AttachmentChip, BarChartColumn, BarSegment, DocBlock, FormField, InlineSpan, MediaKind,
    PanelId, RichDoc,
};

use crate::media_player::{
    MediaKey, MediaStatus, MediaViewSnapshot, MediaVisibilityGlobal, format_media_time,
};
use crate::render_ui::BlockEvent;
use crate::selectable::{SelectableText, SharedSelection};
use crate::text_input::{EditableText, SharedCursor};
use crate::theme::{FONT_MONO, Theme};

/// Semantic display state of an image block or inline image in `render_rich`.
///
/// Both `DocBlock::Image` and `InlineSpan::InlineImage` branch on this classifier, and
/// `test-harness` probes record the exact classified state so tests verify semantic media
/// outcomes without brittle string matching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageViewState {
    Ready(PathBuf),
    Loading,
    Failed,
    Hidden,
}

pub fn classify_image_view_state(
    local_path: Option<&str>,
    failed: bool,
    alt: &str,
) -> ImageViewState {
    if let Some(lp) = local_path
        && !lp.is_empty()
    {
        ImageViewState::Ready(PathBuf::from(lp))
    } else if failed {
        if alt.trim().is_empty() {
            ImageViewState::Hidden
        } else {
            ImageViewState::Failed
        }
    } else {
        ImageViewState::Loading
    }
}

#[cfg(feature = "test-harness")]
fn attach_image_probe(
    el: AnyElement,
    panel_id: PanelId,
    hash: String,
    state: ImageViewState,
) -> AnyElement {
    crate::test_probe::probe_layout(el, move |bounds, clip_bounds, _window, cx| {
        if let Some(probe) = cx.try_global::<crate::test_probe::DesktopTestProbe>() {
            probe.record_rich_image(panel_id, hash, state, bounds, clip_bounds);
        }
    })
}

fn rgb_opt(c: Option<u32>, fallback: Hsla) -> Hsla {
    c.map(|hex| rgb(hex).into()).unwrap_or(fallback)
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn spans_plain_text(spans: &[InlineSpan]) -> String {
    let mut out = String::new();
    for s in spans {
        match s {
            InlineSpan::Text { text, .. } => out.push_str(text),
            InlineSpan::InlineImage { alt, .. } => {
                if !alt.is_empty() {
                    out.push_str(alt);
                }
            }
            InlineSpan::Swatch { .. } => {}
            InlineSpan::Badge { text, .. } => out.push_str(text),
            InlineSpan::LineBreak => out.push('\n'),
        }
    }
    out
}

fn spans_has_rich_inline(spans: &[InlineSpan]) -> bool {
    spans.iter().any(|s| {
        matches!(
            s,
            InlineSpan::InlineImage { .. }
                | InlineSpan::Swatch { .. }
                | InlineSpan::Badge { .. }
        )
    })
}

fn align_items<E: Styled>(el: E, align: Align) -> E {
    match align {
        Align::Left => el.items_start(),
        Align::Center => el.items_center(),
        Align::Right => el.items_end(),
    }
}

/// Transient UI state identifying the most recently copied `DocBlock::CodeBlock` so its Copy
/// button shows `✓ Copied` until either the reset timer expires or the block's text changes
/// (e.g. while an assistant response is still streaming).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopiedCodeBlock {
    pub block_id: String,
    pub text_hash: u64,
    pub text_len: usize,
}

impl CopiedCodeBlock {
    pub fn new(block_id: String, text: &str) -> Self {
        Self {
            block_id,
            text_hash: hash_code_text(text),
            text_len: text.len(),
        }
    }

    pub fn matches(&self, block_id: &str, text: &str) -> bool {
        self.block_id == block_id
            && self.text_len == text.len()
            && self.text_hash == hash_code_text(text)
    }
}

fn hash_code_text(text: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in text.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[allow(clippy::too_many_arguments)]
pub fn render_rich_doc<F>(
    panel_id: PanelId,
    id_prefix: String,
    doc: &RichDoc,
    panel_width_px: f32,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    media_snapshots: Option<&HashMap<String, MediaViewSnapshot>>,
    copied_code_block: Option<&CopiedCodeBlock>,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let mut col = div()
        .flex_none()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(9.0));

    if let Some(ref note) = doc.fallback_note {
        col = col.child(
            div()
                .w_full()
                .min_w_0()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(theme.border_subtle)
                .text_size(px(11.0))
                .text_color(theme.ink_muted)
                .child(note.clone()),
        );
    }

    let content_width_px = panel_width_px.max(160.0);
    for (idx, block) in doc.blocks.iter().enumerate() {
        col = col.child(render_doc_block(
            panel_id,
            format!("{id_prefix}-b{idx}"),
            block,
            content_width_px,
            0xFFFFFF,
            None,
            interactive,
            allow_hover,
            theme,
            selection,
            media_snapshots,
            copied_code_block,
            on_event.clone(),
        ));
    }

    col.into_any_element()
}

fn srgb_luminance(hex: u32) -> f32 {
    let ch = |shift: u32| -> f32 {
        let v = (((hex >> shift) & 0xFF) as f32) / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
}

fn wcag_contrast(a: u32, b: u32) -> f32 {
    let la = srgb_luminance(a);
    let lb = srgb_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Guarantees WCAG >= 4.5:1 readable ink on ANY 24-bit RGB email card or button surface (prevents
/// black-on-black dark cards like Survival Race / Makera / USSA, white-on-white nested light cards,
/// and low-contrast mid-grey/red fills like `#808080` or `#EA4335`).
fn ensure_contrast_hex(surface_bg: u32, candidate: Option<u32>) -> u32 {
    let bg = surface_bg & 0xFFFFFF;
    if let Some(c) = candidate
        && wcag_contrast(bg, c & 0xFFFFFF) >= 4.5
    {
        return c & 0xFFFFFF;
    }
    let light_c = wcag_contrast(bg, 0xF4F4F4);
    let dark_c = wcag_contrast(bg, 0x111111);
    if light_c >= dark_c && light_c >= 4.5 {
        return 0xF4F4F4;
    }
    if dark_c > light_c && dark_c >= 4.5 {
        return 0x111111;
    }
    if wcag_contrast(bg, 0xFFFFFF) >= wcag_contrast(bg, 0x000000) {
        0xFFFFFF
    } else {
        0x000000
    }
}

fn compact_right_width_px(blocks: &[DocBlock], panel_width_px: f32) -> f32 {
    let mut has_badge = false;
    let max_line_chars: usize = blocks
        .iter()
        .map(|b| match b {
            DocBlock::Paragraph { spans, .. } | DocBlock::Heading { spans, .. } => {
                if spans.iter().any(|s| matches!(s, InlineSpan::Badge { .. })) {
                    has_badge = true;
                }
                spans_plain_text(spans)
                    .lines()
                    .map(|l| l.chars().count())
                    .max()
                    .unwrap_or(0)
            }
            _ => 0,
        })
        .max()
        .unwrap_or(0);
    let badge_pad = if has_badge { 18.0 } else { 0.0 };
    let est = (max_line_chars as f32) * 8.6 + 18.0 + badge_pad;
    let upper = (panel_width_px * 0.46).max(110.0);
    est.clamp(60.0, upper)
}

/// Computes content-proportional column fractions (summing to `1.0`) for desktop tables,
/// giving standalone swatch columns a crisp compact ~28px slot without starving text headers.
fn compute_desktop_table_col_fracs(
    headers: &[Vec<InlineSpan>],
    rows: &[Vec<Vec<InlineSpan>>],
    avail_w: f32,
) -> (usize, Vec<f32>, Vec<bool>) {
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if col_count == 0 {
        return (0, Vec::new(), Vec::new());
    }
    let mut is_swatch = vec![false; col_count];
    let mut char_ests = vec![4usize; col_count];
    for ci in 0..col_count {
        let hdr = headers.get(ci).map(Vec::as_slice).unwrap_or(&[]);
        let hdr_empty = hdr.is_empty();
        let all_swatch_rows = !rows.is_empty()
            && rows.iter().all(|r| {
                r.get(ci).is_some_and(|cell| {
                    cell.len() == 1 && matches!(&cell[0], InlineSpan::Swatch { .. })
                })
            });
        if hdr_empty && all_swatch_rows {
            is_swatch[ci] = true;
            continue;
        }
        let mut observe = |cell: &[InlineSpan]| {
            let txt = spans_plain_text(cell);
            let longest = txt
                .trim()
                .lines()
                .map(|l| l.chars().count())
                .max()
                .unwrap_or(0);
            char_ests[ci] = char_ests[ci].max(longest.clamp(4, 34));
        };
        observe(hdr);
        for row in rows {
            if let Some(cell) = row.get(ci) {
                observe(cell);
            }
        }
    }
    let safe_w = avail_w.max(180.0);
    let swatch_frac = (28.0 / safe_w).clamp(0.04, 0.10);
    let swatch_count = is_swatch.iter().filter(|&&s| s).count();
    let total_swatch = swatch_frac * (swatch_count as f32);
    let rem = (1.0 - total_swatch).max(0.2);

    let weights: Vec<f32> = (0..col_count)
        .map(|ci| {
            if is_swatch[ci] {
                0.0
            } else {
                (char_ests[ci] as f32).powf(0.75) + 1.5
            }
        })
        .collect();
    let weight_sum: f32 = weights.iter().sum::<f32>().max(1.0);
    let fracs = (0..col_count)
        .map(|ci| {
            if is_swatch[ci] {
                swatch_frac
            } else {
                rem * (weights[ci] / weight_sum)
            }
        })
        .collect();
    (col_count, fracs, is_swatch)
}

#[allow(clippy::too_many_arguments)]
fn render_doc_block<F>(
    panel_id: PanelId,
    bid: String,
    block: &DocBlock,
    panel_width_px: f32,
    surface_bg: u32,
    inherited_fg: Option<Hsla>,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    media_snapshots: Option<&HashMap<String, MediaViewSnapshot>>,
    copied_code_block: Option<&CopiedCodeBlock>,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let default_ink = inherited_fg.unwrap_or_else(|| rgb(ensure_contrast_hex(surface_bg, None)).into());
    match block {
        DocBlock::Heading {
            level,
            align,
            spans,
        } => {
            let (size, weight, top_pad) = match level {
                1 => (20.0, FontWeight::SEMIBOLD, 6.0),
                2 => (17.0, FontWeight::SEMIBOLD, 8.0),
                3 => (15.0, FontWeight::SEMIBOLD, 6.0),
                _ => (13.5, FontWeight::MEDIUM, 4.0),
            };
            align_items(div().w_full().min_w_0().flex().flex_col().pt(px(top_pad)), *align)
                .child(render_inline_spans(
                    panel_id,
                    bid,
                    spans,
                    size,
                    weight,
                    surface_bg,
                    default_ink,
                    *align,
                    interactive,
                    allow_hover,
                    theme,
                    selection,
                    on_event,
                ))
                .into_any_element()
        }
        DocBlock::Paragraph {
            align,
            truncate,
            spans,
        } => {
            if *truncate {
                let single_line = spans_plain_text(spans).replace(['\r', '\n'], " ");
                let mut any_bold = false;
                let mut any_italic = false;
                let mut first_color: Option<u32> = None;
                let mut shared_link: Option<Option<&str>> = None;
                for s in spans {
                    if let InlineSpan::Text {
                        text,
                        bold,
                        italic,
                        color,
                        link,
                        ..
                    } = s
                    {
                        if *bold {
                            any_bold = true;
                        }
                        if *italic {
                            any_italic = true;
                        }
                        if first_color.is_none() && color.is_some() {
                            first_color = *color;
                        }
                        if !text.trim().is_empty() {
                            match shared_link {
                                None => shared_link = Some(link.as_deref()),
                                Some(prev) if prev != link.as_deref() => shared_link = Some(None),
                                _ => {}
                            }
                        }
                    }
                }
                let whole_link = shared_link.flatten().map(str::to_string);
                let safe_color = first_color.map(|c| ensure_contrast_hex(surface_bg, Some(c)));
                let ink = rgb_opt(safe_color, default_ink);
                let mut el = div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .truncate()
                    .text_size(px(13.5))
                    .line_height(relative(1.42))
                    .font_weight(if any_bold {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(ink);
                if any_italic {
                    el = el.italic();
                }
                el = match align {
                    Align::Center => el.text_center(),
                    Align::Right => el.text_right(),
                    Align::Left => el,
                };
                if let Some(href) = whole_link {
                    el = el.underline();
                    if interactive {
                        let on_ev = on_event.clone();
                        return el
                            .id(SharedString::from(format!("{bid}-tlnk")))
                            .cursor_pointer()
                            .when(allow_hover, |d| d.hover(|s| s.opacity(0.72)))
                            .on_click(move |_, window, cx| {
                                on_ev(
                                    BlockEvent::OpenExternalUrl {
                                        panel_id,
                                        url: href.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            })
                            .child(single_line)
                            .into_any_element();
                    }
                }
                el.child(single_line).into_any_element()
            } else {
                align_items(div().w_full().min_w_0().flex().flex_col(), *align)
                    .child(render_inline_spans(
                        panel_id,
                        bid,
                        spans,
                        13.5,
                        FontWeight::NORMAL,
                        surface_bg,
                        default_ink,
                        *align,
                        interactive,
                        allow_hover,
                        theme,
                        selection,
                        on_event,
                    ))
                    .into_any_element()
            }
        }
        DocBlock::Quote {
            toggle_id,
            collapsed_label,
            expanded,
            blocks,
        } => {
            let tid = toggle_id.clone();
            let on_toggle = on_event.clone();
            let is_collapsible = collapsed_label.is_some();

            let mut wrap = div().w_full().min_w_0().flex().flex_col().gap(px(6.0));
            if is_collapsible {
                let btn_label = if *expanded {
                    "▾ Hide quoted".to_string()
                } else {
                    format!(
                        "⋯ {}",
                        collapsed_label
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Show quoted text")
                    )
                };
                wrap = wrap.child(
                    div().w_full().flex().items_start().child(
                        div()
                            .id(SharedString::from(format!("{bid}-qt")))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(theme.inset_bg)
                            .border_1()
                            .border_color(theme.border_subtle)
                            .text_size(px(11.0))
                            .text_color(theme.ink_secondary)
                            .when(interactive, |d| {
                                d.cursor_pointer()
                                    .when(allow_hover, |d| {
                                        d.hover(|s| s.border_color(theme.border_focused))
                                    })
                                    .on_click(move |_, window, cx| {
                                        on_toggle(
                                            BlockEvent::ToggleRichQuote {
                                                panel_id,
                                                quote_key: tid.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                            })
                            .child(btn_label),
                    ),
                );
            }

            if *expanded || !is_collapsible {
                wrap = wrap.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .pl(px(12.0))
                        .border_l_2()
                        .border_color(theme.border_preview)
                        .flex()
                        .flex_col()
                        .gap(px(7.0))
                        .children(blocks.iter().enumerate().map(|(i, inner)| {
                            render_doc_block(
                                panel_id,
                                format!("{bid}-q{i}"),
                                inner,
                                panel_width_px,
                                surface_bg,
                                Some(theme.ink_secondary),
                                interactive,
                                allow_hover,
                                theme,
                                selection,
                                media_snapshots,
                                copied_code_block,
                                on_event.clone(),
                            )
                        })),
                );
            }

            wrap.into_any_element()
        }
        DocBlock::List { ordered, items } => div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .children(items.iter().enumerate().map(|(idx, item_blocks)| {
                let marker = if *ordered {
                    format!("{}.", idx + 1)
                } else {
                    "•".to_string()
                };
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(18.0))
                            .flex_none()
                            .text_size(px(13.0))
                            .text_color(theme.ink_muted)
                            .child(marker),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .children(item_blocks.iter().enumerate().map(|(bi, inner)| {
                                render_doc_block(
                                    panel_id,
                                    format!("{bid}-li{idx}-{bi}"),
                                    inner,
                                    panel_width_px,
                                    surface_bg,
                                    inherited_fg,
                                    interactive,
                                    allow_hover,
                                    theme,
                                    selection,
                                    media_snapshots,
                                    copied_code_block,
                                    on_event.clone(),
                                )
                            })),
                    )
            }))
            .into_any_element(),
        DocBlock::CodeBlock { text } => {
            let is_copied = copied_code_block.is_some_and(|c| c.matches(&bid, text));
            let code_text = SharedString::from(std::sync::Arc::<str>::from(text.as_str()));
            let copy_block_id = bid.clone();
            let copy_text = code_text.clone();
            let on_press = on_event.clone();
            let on_copy = on_event;
            let copy_btn = div()
                .id(SharedString::from(format!("{bid}-copy")))
                .flex_none()
                .h(px(20.0))
                .px(px(7.0))
                .rounded(px(5.0))
                .bg(if is_copied {
                    theme.ink
                } else {
                    theme.panel_focused_bg
                })
                .border_1()
                .border_color(if is_copied {
                    theme.ink
                } else {
                    theme.border
                })
                .flex()
                .items_center()
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_copied {
                    theme.ink_inverse
                } else {
                    theme.ink_secondary
                })
                .when(interactive, |d| {
                    d.cursor_pointer()
                        .when(allow_hover && !is_copied, |h| {
                            h.hover(|s| s.border_color(theme.border_focused).text_color(theme.ink))
                        })
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            on_press(BlockEvent::PressCodeCopyButton { panel_id }, window, cx);
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_copy(
                                BlockEvent::CopyCodeBlock {
                                    panel_id,
                                    block_id: copy_block_id.clone(),
                                    text: copy_text.clone(),
                                },
                                window,
                                cx,
                            );
                        })
                })
                .child(if is_copied { "✓ Copied" } else { "Copy" });

            #[cfg(feature = "test-harness")]
            let copy_btn: AnyElement = {
                let probe_bid = bid.clone();
                crate::test_probe::probe_layout(
                    copy_btn.into_any_element(),
                    move |bounds, clip_bounds, _window, cx| {
                        if let Some(probe) = cx.try_global::<crate::test_probe::DesktopTestProbe>()
                        {
                            probe.record_code_copy_button(
                                panel_id,
                                probe_bid,
                                is_copied,
                                bounds,
                                clip_bounds,
                            );
                        }
                    },
                )
            };
            #[cfg(not(feature = "test-harness"))]
            let copy_btn: AnyElement = copy_btn.into_any_element();

            div()
                .w_full()
                .min_w_0()
                .rounded(px(7.0))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(theme.border_subtle)
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(px(7.0))
                        .pt(px(6.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .child(copy_btn),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(px(11.0))
                        .pt(px(4.0))
                        .pb(px(11.0))
                        .font_family(FONT_MONO)
                        .text_size(px(12.0))
                        .line_height(relative(1.5))
                        .text_color(theme.ink)
                        .child(if interactive {
                            SelectableText::new(
                                format!("{bid}-code"),
                                code_text,
                                selection.clone(),
                                theme.text_selection_bg,
                            )
                            .into_any_element()
                        } else {
                            code_text.into_any_element()
                        }),
                )
                .into_any_element()
        }
        DocBlock::Rule => div()
            .w_full()
            .h(px(1.0))
            .my(px(4.0))
            .bg(theme.border_subtle)
            .into_any_element(),
        DocBlock::Image {
            hash,
            local_path,
            alt,
            width,
            height,
            link,
            align,
            is_avatar,
            failed,
            ..
        } => render_image_block(
            panel_id,
            bid,
            hash,
            local_path.as_deref(),
            alt,
            *width,
            *height,
            link.as_deref(),
            *align,
            *is_avatar,
            *failed,
            panel_width_px,
            interactive,
            theme,
            on_event,
        ),
        DocBlock::Table {
            headers,
            rows,
            col_aligns,
        } => {
            let (col_count, col_fracs, is_swatch_col) =
                compute_desktop_table_col_fracs(headers, rows, panel_width_px);
            if col_count == 0 {
                return div().into_any_element();
            }
            let mut tbl = div()
                .flex_none()
                .w_full()
                .min_w_0()
                .rounded(px(7.0))
                .border_1()
                .border_color(theme.border_subtle)
                .overflow_hidden()
                .flex()
                .flex_col();

            if !headers.is_empty() {
                tbl = tbl.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .bg(theme.inset_bg)
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .children((0..col_count).map(|ci| {
                            let cell = headers.get(ci).map(Vec::as_slice).unwrap_or(&[]);
                            let calign = col_aligns.get(ci).copied().unwrap_or(Align::Left);
                            let hpad = if is_swatch_col[ci] { 4.0 } else { 8.0 };
                            div()
                                .w(relative(col_fracs[ci]))
                                .min_w_0()
                                .px(px(hpad))
                                .py(px(6.0))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.ink)
                                .child(render_inline_spans(
                                    panel_id,
                                    format!("{bid}-th{ci}"),
                                    cell,
                                    11.5,
                                    FontWeight::SEMIBOLD,
                                    0xF5F5F5,
                                    theme.ink,
                                    calign,
                                    interactive,
                                    allow_hover,
                                    theme,
                                    selection,
                                    on_event.clone(),
                                ))
                                .id(SharedString::from(format!("{bid}-th{ci}")))
                        })),
                );
            }

            for (ri, row) in rows.iter().enumerate() {
                tbl = tbl.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .when(ri > 0, |d| d.border_t_1().border_color(theme.border_subtle))
                        .flex()
                        .flex_row()
                        .items_center()
                        .children((0..col_count).map(|ci| {
                            let cell = row.get(ci).map(Vec::as_slice).unwrap_or(&[]);
                            let calign = col_aligns.get(ci).copied().unwrap_or(Align::Left);
                            let hpad = if is_swatch_col[ci] { 4.0 } else { 8.0 };
                            div()
                                .w(relative(col_fracs[ci]))
                                .min_w_0()
                                .px(px(hpad))
                                .py(px(6.0))
                                .text_size(px(12.5))
                                .text_color(default_ink)
                                .child(render_inline_spans(
                                    panel_id,
                                    format!("{bid}-td{ri}-{ci}"),
                                    cell,
                                    12.5,
                                    FontWeight::NORMAL,
                                    surface_bg,
                                    default_ink,
                                    calign,
                                    interactive,
                                    allow_hover,
                                    theme,
                                    selection,
                                    on_event.clone(),
                                ))
                        })),
                );
            }
            tbl.into_any_element()
        }
        DocBlock::Card {
            bg,
            fg,
            border,
            padding_px,
            radius_px,
            max_width_px,
            align,
            blocks,
        } => render_card_block(
            panel_id,
            bid,
            *bg,
            *fg,
            *border,
            *padding_px,
            *radius_px,
            *max_width_px,
            *align,
            blocks,
            panel_width_px,
            surface_bg,
            interactive,
            allow_hover,
            theme,
            selection,
            media_snapshots,
            copied_code_block,
            on_event,
        ),
        DocBlock::Columns { cols } => render_columns_block(
            panel_id,
            bid,
            cols,
            panel_width_px,
            surface_bg,
            inherited_fg,
            interactive,
            allow_hover,
            theme,
            selection,
            media_snapshots,
            copied_code_block,
            on_event,
        ),
        DocBlock::ButtonLink {
            label,
            href,
            bg,
            fg,
            align,
            full_width,
        } => {
            let url = href.clone();
            let has_fill = bg.is_some();
            let fill = if has_fill {
                rgb_opt(*bg, theme.ink)
            } else {
                theme.inset_bg
            };
            let text_col = if let Some(bg_hex) = *bg {
                rgb(ensure_contrast_hex(bg_hex, *fg)).into()
            } else {
                theme.ink
            };
            // Very light sender fills (e.g. `#f5f5f5` on `#ffffff`) get a subtle hairline border for crispness.
            let is_light_fill = bg.is_some_and(|c| {
                let r = ((c >> 16) & 0xFF) as f32;
                let g = ((c >> 8) & 0xFF) as f32;
                let b = (c & 0xFF) as f32;
                (0.299 * r + 0.587 * g + 0.114 * b) > 224.0
            });
            let bordered = !has_fill || is_light_fill;
            let border_col = if !has_fill {
                theme.border_focused
            } else {
                theme.border
            };
            let radius = if *full_width { 12.0 } else { 20.0 };
            let btn = div()
                .id(SharedString::from(format!("{bid}-btn")))
                .when(*full_width, |d| {
                    d.w_full()
                        .py(px(11.0))
                        .px(px(16.0))
                        .flex()
                        .items_center()
                        .justify_center()
                })
                .when(!*full_width, |d| d.px(px(18.0)).py(px(8.0)))
                .rounded(px(radius))
                .bg(fill)
                .when(bordered, |d| d.border_1().border_color(border_col))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(text_col)
                .when(interactive, |d| {
                    d.cursor_pointer()
                        .when(allow_hover, |d| {
                            if !has_fill || is_light_fill {
                                d.hover(|s| s.bg(theme.cursor_bg))
                            } else {
                                d.hover(|s| s.opacity(0.86))
                            }
                        })
                        .on_click(move |_, window, cx| {
                            on_event(
                                BlockEvent::OpenExternalUrl {
                                    panel_id,
                                    url: url.clone(),
                                },
                                window,
                                cx,
                            );
                        })
                })
                .child(label.clone());

            align_items(div().w_full().min_w_0().flex().flex_col().py(px(4.0)), *align)
                .child(btn)
                .into_any_element()
        }
        DocBlock::Media {
            media_id,
            kind,
            src_url,
            poster_local_path,
            width,
            height,
            autoplay,
            muted,
            looping,
            fallback_label,
            ..
        } => render_media_block(
            panel_id,
            bid,
            media_id,
            *kind,
            src_url,
            poster_local_path.as_deref(),
            *width,
            *height,
            *autoplay,
            *muted,
            *looping,
            fallback_label,
            panel_width_px,
            interactive,
            allow_hover,
            theme,
            media_snapshots.and_then(|m| m.get(media_id)),
            on_event,
        ),
        DocBlock::BarChart {
            bars,
            max_height_px,
        } => render_bar_chart_block(bars, *max_height_px, surface_bg, theme),
        DocBlock::SegmentedBar {
            segments,
            height_px,
        } => render_segmented_bar_block(segments, *height_px),
    }
}

fn render_bar_chart_block(
    bars: &[BarChartColumn],
    max_height_px: u16,
    surface_bg: u32,
    theme: &Theme,
) -> AnyElement {
    if bars.is_empty() {
        return div().into_any_element();
    }
    let chart_h = (max_height_px as f32).clamp(48.0, 112.0);
    let max_bar_val = bars
        .iter()
        .map(|b| b.segments.iter().map(|s| s.value as f32).sum::<f32>())
        .fold(0.0f32, f32::max);
    let scale_max = (max_height_px as f32).max(max_bar_val).max(1.0);
    let bar_gap = if bars.len() > 14 {
        2.0
    } else if bars.len() > 8 {
        4.0
    } else {
        7.0
    };
    let label_ink = rgb(ensure_contrast_hex(surface_bg, Some(0x525252)));

    let bars_row = div()
        .w_full()
        .h(px(chart_h))
        .flex()
        .flex_row()
        .items_end()
        .gap(px(bar_gap))
        .children(bars.iter().map(|col| {
            let active: Vec<&BarSegment> = col.segments.iter().filter(|s| s.value > 0).collect();
            let mut bar_col = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .justify_end();
            for (si, seg) in active.iter().enumerate() {
                let seg_h = ((seg.value as f32 / scale_max) * chart_h)
                    .max(2.0)
                    .min(chart_h);
                let mut piece = div().w_full().h(px(seg_h)).bg(rgb(seg.color));
                if si == 0 {
                    piece = piece.rounded_t(px(1.5));
                }
                bar_col = bar_col.child(piece);
            }
            bar_col
        }));

    let mut wrap = div()
        .w_full()
        .min_w_0()
        .pt(px(4.0))
        .flex()
        .flex_col()
        .child(bars_row)
        .child(div().w_full().h(px(1.0)).bg(theme.border_subtle));

    if bars.iter().any(|b| !b.label.is_empty()) {
        wrap = wrap.child(
            div()
                .w_full()
                .pt(px(4.0))
                .flex()
                .flex_row()
                .gap(px(bar_gap))
                .children(bars.iter().map(|col| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_center()
                        .text_size(px(10.0))
                        .text_color(label_ink)
                        .truncate()
                        .child(col.label.clone())
                })),
        );
    }
    wrap.into_any_element()
}

fn render_segmented_bar_block(segments: &[BarSegment], height_px: u8) -> AnyElement {
    let active: Vec<&BarSegment> = segments.iter().filter(|s| s.value > 0).collect();
    if active.is_empty() {
        return div().into_any_element();
    }
    let total: f32 = active.iter().map(|s| s.value as f32).sum::<f32>().max(1.0);
    let h = (height_px as f32).clamp(6.0, 20.0);
    div()
        .w_full()
        .min_w_0()
        .h(px(h))
        .rounded(px(3.0))
        .overflow_hidden()
        .flex()
        .flex_row()
        .children(active.into_iter().map(|seg| {
            div()
                .h_full()
                .w(relative(seg.value as f32 / total))
                .bg(rgb(seg.color))
        }))
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_image_block<F>(
    panel_id: PanelId,
    bid: String,
    hash: &str,
    local_path: Option<&str>,
    alt: &str,
    width: Option<u16>,
    height: Option<u16>,
    link: Option<&str>,
    align: Align,
    is_avatar: bool,
    failed: bool,
    panel_width_px: f32,
    interactive: bool,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let max_w = panel_width_px.clamp(80.0, 680.0);
    let max_h = 560.0_f32;
    let view_state = classify_image_view_state(local_path, failed, alt);

    let inner_el: AnyElement = match &view_state {
        ImageViewState::Ready(lp) => {
            let fallback_alt = alt.to_string();
            let fallback_bg = theme.inset_bg;
            let fallback_border = theme.border_subtle;
            let fallback_fg = theme.ink_muted;
            let tiny_ui_icon = width.is_some_and(|w| w <= 24) && height.is_some_and(|h| h <= 24);
            let radius = if tiny_ui_icon {
                0.0
            } else if is_avatar {
                10.0
            } else {
                6.0
            };
            let mut im = img(lp.clone())
                .rounded(px(radius))
                .object_fit(ObjectFit::Contain)
                .with_fallback(move || {
                    if fallback_alt.trim().is_empty() {
                        div().into_any_element()
                    } else {
                        div()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(fallback_bg)
                            .border_1()
                            .border_color(fallback_border)
                            .text_size(px(11.0))
                            .text_color(fallback_fg)
                            .child(fallback_alt.clone())
                            .into_any_element()
                    }
                });
            if let (Some(w), Some(h)) = (width, height)
                && w > 0
                && h > 0
            {
                let wf = w as f32;
                let hf = h as f32;
                let scale = (max_w / wf).min(max_h / hf).min(1.0);
                im = im
                    .w(px((wf * scale).max(12.0)))
                    .h(px((hf * scale).max(12.0)));
            } else if is_avatar {
                let side = width
                    .or(height)
                    .map(|v| (v as f32).clamp(24.0, 56.0))
                    .unwrap_or(40.0);
                im = im.w(px(side)).h(px(side));
            } else {
                let target_w = width.map(|w| (w as f32).min(max_w)).unwrap_or(max_w);
                let target_h = height
                    .map(|h| (h as f32).clamp(24.0, max_h))
                    .unwrap_or(360.0);
                im = im.max_w(px(target_w)).max_h(px(target_h));
            }
            im.into_any_element()
        }
        ImageViewState::Hidden => {
            #[cfg(feature = "test-harness")]
            crate::test_probe::record_hidden_image(panel_id, hash.to_string());
            #[cfg(not(feature = "test-harness"))]
            let _ = hash;
            return div().into_any_element();
        }
        ImageViewState::Failed => {
            let is_compact_icon = is_avatar
                || (width.is_some_and(|w| w <= 56) && height.is_none_or(|h| h <= 56))
                || max_w <= 64.0;
            if is_compact_icon {
                let side = width
                    .or(height)
                    .map(|v| (v as f32).clamp(20.0, 44.0))
                    .unwrap_or(28.0);
                div()
                    .flex_none()
                    .w(px(side))
                    .h(px(side))
                    .rounded(px(6.0))
                    .bg(theme.inset_bg)
                    .border_1()
                    .border_color(theme.border_subtle)
                    .into_any_element()
            } else {
                div()
                    .max_w(px(max_w))
                    .overflow_hidden()
                    .px(px(9.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(theme.inset_bg)
                    .border_1()
                    .border_color(theme.border_subtle)
                    .text_size(px(11.0))
                    .text_color(theme.ink_muted)
                    .truncate()
                    .child(alt.to_string())
                    .into_any_element()
            }
        }
        ImageViewState::Loading => {
            let is_compact_icon = is_avatar
                || (width.is_some_and(|w| w <= 56) && height.is_none_or(|h| h <= 56))
                || max_w <= 64.0;
            if is_compact_icon {
                let side = width
                    .or(height)
                    .map(|v| (v as f32).clamp(20.0, 48.0))
                    .unwrap_or(32.0);
                div()
                    .flex_none()
                    .w(px(side))
                    .h(px(side))
                    .rounded(px(if is_avatar { 9.0 } else { 6.0 }))
                    .bg(theme.inset_bg)
                    .border_1()
                    .border_color(theme.border_subtle)
                    .into_any_element()
            } else if let (Some(w), Some(h)) = (width, height)
                && w > 0
                && h > 0
            {
                let wf = w as f32;
                let hf = h as f32;
                let scale = (max_w / wf).min(max_h / hf).min(1.0);
                let rw = (wf * scale).max(24.0);
                let rh = (hf * scale).clamp(24.0, 260.0);
                div()
                    .w(px(rw))
                    .h(px(rh))
                    .overflow_hidden()
                    .rounded(px(8.0))
                    .bg(theme.inset_bg)
                    .border_1()
                    .border_color(theme.border_subtle)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.0))
                    .text_color(theme.ink_muted)
                    .when(rw >= 110.0 && rh >= 36.0 && !alt.trim().is_empty(), |d| {
                        d.px(px(8.0)).truncate().child(alt.to_string())
                    })
                    .into_any_element()
            } else {
                let caption = if alt.trim().is_empty() {
                    "Loading image…".to_string()
                } else {
                    format!("{alt} · loading…")
                };
                div()
                    .max_w(px(max_w))
                    .overflow_hidden()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .bg(theme.inset_bg)
                    .border_1()
                    .border_color(theme.border_subtle)
                    .text_size(px(11.0))
                    .text_color(theme.ink_muted)
                    .truncate()
                    .child(caption)
                    .into_any_element()
            }
        }
    };

    #[cfg(feature = "test-harness")]
    let inner_el = attach_image_probe(inner_el, panel_id, hash.to_string(), view_state);
    #[cfg(not(feature = "test-harness"))]
    let _ = (panel_id, hash);

    let mut container = align_items(div().w_full().min_w_0().flex().flex_col(), align);
    if let Some(href) = link
        && interactive
    {
        let href = href.to_string();
        container = container.child(
            div()
                .id(SharedString::from(format!("{bid}-imgl")))
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    on_event(
                        BlockEvent::OpenExternalUrl {
                            panel_id,
                            url: href.clone(),
                        },
                        window,
                        cx,
                    );
                })
                .child(inner_el),
        );
    } else {
        container = container.child(inner_el);
    }
    container.into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_card_block<F>(
    panel_id: PanelId,
    bid: String,
    bg: Option<u32>,
    fg: Option<u32>,
    border: Option<u32>,
    padding_px: u8,
    radius_px: u8,
    max_width_px: Option<u16>,
    align: Align,
    blocks: &[DocBlock],
    panel_width_px: f32,
    surface_bg: u32,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    media_snapshots: Option<&HashMap<String, MediaViewSnapshot>>,
    copied_code_block: Option<&CopiedCodeBlock>,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let effective_bg = bg.unwrap_or(surface_bg);
    let safe_fg_hex = ensure_contrast_hex(effective_bg, fg);
    let card_fg = Some(rgb(safe_fg_hex).into());
    if let Some(mw) = max_width_px
        && mw <= 72
        && blocks.len() <= 1
    {
        let side = (mw as f32).clamp(16.0, 72.0);
        let pad = (padding_px as f32).clamp(0.0, 8.0);
        let rad = (radius_px as f32).min(side / 2.0 + pad);
        let mut badge = div()
            .flex_none()
            .w(px(side + pad * 2.0))
            .h(px(side + pad * 2.0))
            .p(px(pad))
            .rounded(px(rad))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center();
        if let Some(bg_hex) = bg {
            badge = badge.bg(rgb(bg_hex));
        }
        if let Some(border_hex) = border {
            badge = badge.border_1().border_color(rgb(border_hex));
        }
        if let Some(inner) = blocks.first() {
            badge = badge.child(render_doc_block(
                panel_id,
                format!("{bid}-b0"),
                inner,
                side,
                effective_bg,
                card_fg,
                interactive,
                allow_hover,
                theme,
                selection,
                media_snapshots,
                copied_code_block,
                on_event.clone(),
            ));
        }
        return align_items(div().w_full().min_w_0().flex().flex_col(), align)
            .child(badge)
            .into_any_element();
    }

    let pad = (padding_px as f32).clamp(10.0, 20.0);
    let rad = (radius_px as f32).clamp(0.0, 22.0);
    let card_avail = max_width_px
        .map(|w| (w as f32).min(panel_width_px))
        .unwrap_or(panel_width_px);
    let mut box_el = align_items(
        div()
            .w_full()
            .when_some(max_width_px, |d, mw| d.max_w(px(mw as f32)))
            .min_w_0()
            .p(px(pad))
            .rounded(px(rad))
            .flex()
            .flex_col()
            .gap(px(10.0)),
        align,
    );
    if let Some(bg_hex) = bg {
        box_el = box_el.bg(rgb(bg_hex));
    }
    if let Some(border_hex) = border {
        box_el = box_el.border_1().border_color(rgb(border_hex));
    }
    for (i, inner) in blocks.iter().enumerate() {
        box_el = box_el.child(render_doc_block(
            panel_id,
            format!("{bid}-c{i}"),
            inner,
            (card_avail - pad * 2.0).max(160.0),
            effective_bg,
            card_fg,
            interactive,
            allow_hover,
            theme,
            selection,
            media_snapshots,
            copied_code_block,
            on_event.clone(),
        ));
    }
    if max_width_px.is_some() && align != Align::Left {
        align_items(div().w_full().min_w_0().flex().flex_col(), align)
            .child(box_el)
            .into_any_element()
    } else {
        box_el.into_any_element()
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_columns_block<F>(
    panel_id: PanelId,
    bid: String,
    cols: &[Vec<DocBlock>],
    panel_width_px: f32,
    surface_bg: u32,
    inherited_fg: Option<Hsla>,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    media_snapshots: Option<&HashMap<String, MediaViewSnapshot>>,
    copied_code_block: Option<&CopiedCodeBlock>,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let col_kinds = classify_columns(cols, panel_width_px);
    let is_step_bar = cols.len() >= 2 && col_kinds.iter().all(|k| *k == ColKind::StepBadge);
    let all_icons_or_thumbs = cols.len() >= 2
        && cols.len() <= 6
        && col_kinds
            .iter()
            .all(|k| matches!(k, ColKind::Icon(_) | ColKind::Thumbnail(_)));
    let has_flexible = col_kinds
        .iter()
        .any(|k| matches!(k, ColKind::Flexible | ColKind::StepBadge));
    let is_transaction_row = cols.len() == 3
        && matches!(col_kinds[0], ColKind::Icon(_))
        && matches!(col_kinds[2], ColKind::CompactRight);
    let is_list_item_row = cols.len() == 3
        && matches!(col_kinds[0], ColKind::CompactLead(_))
        && matches!(col_kinds[1], ColKind::Flexible)
        && matches!(col_kinds[2], ColKind::CompactRight);
    let is_heading_legend_row = cols.len() == 2
        && matches!(col_kinds[0], ColKind::CompactLead(w) if w >= 80.0)
        && matches!(col_kinds[1], ColKind::Flexible);
    let is_kv_row = cols.len() == 2
        && matches!(col_kinds[0], ColKind::Flexible)
        && matches!(col_kinds[1], ColKind::CompactRight);
    let is_media_row = !is_step_bar
        && !all_icons_or_thumbs
        && !is_list_item_row
        && !is_heading_legend_row
        && col_kinds
            .iter()
            .any(|k| matches!(k, ColKind::Icon(_) | ColKind::Thumbnail(_) | ColKind::CompactRight));
    let stack = if all_icons_or_thumbs {
        panel_width_px < 180.0
    } else if is_step_bar {
        panel_width_px < 260.0
    } else if is_heading_legend_row {
        panel_width_px < 440.0
    } else if is_list_item_row {
        panel_width_px < 240.0
    } else if is_media_row || is_kv_row {
        panel_width_px < 220.0
    } else {
        panel_width_px < 340.0 || cols.len() > 3
    };
    let compact_widths: Vec<f32> = cols
        .iter()
        .zip(col_kinds.iter())
        .map(|(c, k)| match k {
            ColKind::CompactRight => compact_right_width_px(c, panel_width_px),
            _ => 0.0,
        })
        .collect();
    let flex_count = col_kinds
        .iter()
        .filter(|k| {
            matches!(k, ColKind::Flexible | ColKind::StepBadge)
                || (!has_flexible && matches!(k, ColKind::CompactRight))
        })
        .count()
        .max(1);
    let fixed_used: f32 = col_kinds
        .iter()
        .enumerate()
        .map(|(ci, k)| match k {
            ColKind::Icon(w) | ColKind::Thumbnail(w) => *w + 8.0,
            ColKind::CompactLead(w) => *w,
            ColKind::CompactRight if has_flexible => compact_widths[ci],
            _ => 0.0,
        })
        .sum();
    let gap = if is_step_bar {
        8.0
    } else if is_list_item_row {
        10.0
    } else if all_icons_or_thumbs {
        12.0
    } else {
        14.0
    };
    let flex_col_w = if stack {
        panel_width_px
    } else {
        let gaps = gap * (cols.len().saturating_sub(1) as f32);
        ((panel_width_px - fixed_used - gaps) / (flex_count as f32)).max(90.0)
    };

    let mut row = div().w_full().min_w_0().flex().gap(px(gap));
    row = if stack {
        row.flex_col()
    } else if all_icons_or_thumbs {
        row.flex_row().items_center().justify_center().py(px(4.0))
    } else if is_step_bar {
        row.flex_row().items_start().py(px(6.0))
    } else if is_transaction_row {
        row.flex_row()
            .items_center()
            .py(px(7.0))
            .border_b_1()
            .border_color(theme.border_subtle)
    } else if is_list_item_row {
        row.flex_row().items_start().py(px(3.0))
    } else if is_heading_legend_row {
        row.flex_row().items_center().py(px(2.0))
    } else if is_kv_row {
        row.flex_row().items_center().py(px(4.0))
    } else if col_kinds.iter().any(|k| matches!(k, ColKind::Thumbnail(_)))
        && !col_kinds.iter().any(|k| matches!(k, ColKind::CompactRight))
    {
        row.flex_row().items_start().py(px(4.0))
    } else if is_media_row {
        row.flex_row().items_center().py(px(3.0))
    } else {
        row.flex_row().items_start()
    };

    for (ci, (col_blocks, kind)) in cols.iter().zip(col_kinds.iter()).enumerate() {
        let (mut col_div, col_w) = match kind {
            ColKind::Icon(w) if !stack => {
                let cw = (*w).clamp(24.0, 56.0);
                (div().flex_none().w(px(cw)).flex().flex_col().items_center(), cw)
            }
            ColKind::Thumbnail(w) if !stack => {
                let cw = (*w).clamp(64.0, 148.0);
                (div().flex_none().w(px(cw)).flex().flex_col().items_center(), cw)
            }
            ColKind::CompactLead(w) if !stack => (
                div().flex_none().w(px(*w)).flex().flex_col().items_start(),
                *w,
            ),
            ColKind::CompactRight if !stack && !has_flexible => (
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(2.0)),
                flex_col_w,
            ),
            ColKind::CompactRight if !stack => {
                let cw = compact_widths[ci];
                (
                    div()
                        .flex_none()
                        .w(px(cw))
                        .flex()
                        .flex_col()
                        .items_end()
                        .gap(px(2.0)),
                    cw,
                )
            }
            ColKind::StepBadge if !stack => (
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0)),
                flex_col_w,
            ),
            _ => (
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(if is_transaction_row || is_list_item_row {
                        2.0
                    } else if is_media_row {
                        4.0
                    } else {
                        8.0
                    })),
                flex_col_w,
            ),
        };
        col_div = col_div.children(col_blocks.iter().enumerate().map(|(bi, inner)| {
            let row_fg = if is_transaction_row && bi > 0 {
                Some(theme.ink_secondary)
            } else {
                inherited_fg
            };
            render_doc_block(
                panel_id,
                format!("{bid}-col{ci}-{bi}"),
                inner,
                col_w,
                surface_bg,
                row_fg,
                interactive,
                allow_hover,
                theme,
                selection,
                media_snapshots,
                copied_code_block,
                on_event.clone(),
            )
        }));
        let col_el = col_div.into_any_element();
        #[cfg(feature = "test-harness")]
        let col_el = {
            let cid = format!("{bid}-col{ci}");
            crate::test_probe::probe_layout(col_el, move |bounds, _clip, _window, cx| {
                if let Some(probe) = cx.try_global::<crate::test_probe::DesktopTestProbe>() {
                    probe.record_rich_column_bounds(panel_id, cid, bounds);
                }
            })
        };
        row = row.child(col_el);
    }
    row.into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ColKind {
    Icon(f32),
    Thumbnail(f32),
    CompactLead(f32),
    StepBadge,
    CompactRight,
    Flexible,
}

fn classify_columns(cols: &[Vec<DocBlock>], panel_width_px: f32) -> Vec<ColKind> {
    let mut kinds: Vec<ColKind> = cols.iter().map(|c| classify_column(c)).collect();
    if cols.len() >= 2 && cols.len() <= 3 && kinds[0] == ColKind::Flexible {
        // Pattern 1: Leading compact metric/count column (e.g. `3.2k | Title+Message+Tag | Ongoing`).
        if cols[0].len() == 1
            && let DocBlock::Paragraph {
                align: Align::Left,
                spans,
                ..
            } = &cols[0][0]
            && !spans
                .iter()
                .any(|s| matches!(s, InlineSpan::LineBreak | InlineSpan::InlineImage { .. }))
        {
            let chars = spans_plain_text(spans).trim().chars().count();
            let has_rich_flex_sibling = cols[1..].iter().zip(kinds[1..].iter()).any(|(c, k)| {
                *k == ColKind::Flexible
                    && (c.len() >= 2
                        || c.iter().any(|b| match b {
                            DocBlock::Paragraph { spans, .. } | DocBlock::Heading { spans, .. } => {
                                spans_plain_text(spans).chars().count() > 16
                            }
                            _ => true,
                        }))
            });
            if (1..=8).contains(&chars) && has_rich_flex_sibling {
                kinds[0] = ColKind::CompactLead(54.0);
                return kinds;
            }
        }
        // Pattern 2: Compact section heading paired with a right-aligned legend/metadata line.
        if cols.len() == 2
            && matches!(kinds[1], ColKind::Flexible | ColKind::CompactRight)
            && cols[0].len() == 1
            && cols[1].len() == 1
            && let DocBlock::Heading { spans: h_spans, .. } = &cols[0][0]
            && let DocBlock::Paragraph {
                align: Align::Right,
                spans: p_spans,
                ..
            } = &cols[1][0]
        {
            let h_chars = spans_plain_text(h_spans).trim().chars().count();
            let p_chars = spans_plain_text(p_spans).trim().chars().count();
            let p_has_swatches = p_spans.iter().any(|s| matches!(s, InlineSpan::Swatch { .. }));
            if (1..=28).contains(&h_chars) && (p_chars > 20 || p_has_swatches) {
                let lead_w = ((h_chars as f32) * 8.5 + 18.0)
                    .clamp(96.0, (panel_width_px * 0.42).max(110.0));
                kinds[0] = ColKind::CompactLead(lead_w);
                kinds[1] = ColKind::Flexible;
            }
        }
    }
    kinds
}

fn classify_column(blocks: &[DocBlock]) -> ColKind {
    if blocks.len() == 1
        && let DocBlock::Image {
            is_avatar,
            width,
            height,
            ..
        } = &blocks[0]
    {
        if *is_avatar || (width.is_some_and(|w| w <= 60) && height.is_none_or(|h| h <= 60)) {
            let side = width
                .or(*height)
                .map(|v| (v as f32).clamp(24.0, 56.0))
                .unwrap_or(40.0);
            return ColKind::Icon(side);
        }
        if width.is_some_and(|w| w <= 160) && height.is_none_or(|h| h <= 160) {
            let w = width.map(|v| (v as f32).clamp(64.0, 140.0)).unwrap_or(112.0);
            return ColKind::Thumbnail(w);
        }
    }
    if blocks.len() == 2
        && matches!(
            &blocks[0],
            DocBlock::Card {
                max_width_px: Some(w),
                ..
            } if *w <= 32
        )
        && matches!(&blocks[1], DocBlock::Paragraph { align: Align::Center, .. })
    {
        return ColKind::StepBadge;
    }
    if (1..=2).contains(&blocks.len())
        && blocks
            .iter()
            .all(|b| matches!(b, DocBlock::Paragraph { align: Align::Right, .. }))
    {
        let chars: usize = blocks
            .iter()
            .map(|b| match b {
                DocBlock::Paragraph { spans, .. } => spans_plain_text(spans).chars().count(),
                _ => 999,
            })
            .sum();
        if chars > 0 && chars <= 48 {
            return ColKind::CompactRight;
        }
    }
    ColKind::Flexible
}

#[allow(clippy::too_many_arguments)]
fn render_inline_spans<F>(
    panel_id: PanelId,
    bid: String,
    spans: &[InlineSpan],
    font_size: f32,
    base_weight: FontWeight,
    surface_bg: u32,
    base_color: Hsla,
    align: Align,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    // Default path (all headings, paragraphs, links, bold/colored/italic/code prose without inline
    // images): render as ONE contiguous `SelectableText::rich` so 100% of email text is selectable
    // by default (click-drag across styled runs, double-click word, triple-click paragraph, Cmd+C)
    // while clean clicks without dragging activate inline links!
    if !spans_has_rich_inline(spans) {
        let mut full_text = String::new();
        let mut style_runs = Vec::new();
        let mut link_runs: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for span in spans {
            match span {
                InlineSpan::LineBreak => full_text.push('\n'),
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
                    if text.is_empty() {
                        continue;
                    }
                    let start = full_text.len();
                    full_text.push_str(text);
                    let end = full_text.len();
                    let safe_color = color.map(|c| ensure_contrast_hex(surface_bg, Some(c)));
                    let ink = rgb_opt(safe_color, base_color);
                    let has_style = *bold
                        || *italic
                        || *underline
                        || *strike
                        || *code
                        || safe_color.is_some()
                        || link.is_some();
                    if has_style {
                        style_runs.push((
                            start..end,
                            HighlightStyle {
                                color: safe_color.map(|_| ink),
                                font_weight: (*bold).then_some(FontWeight::SEMIBOLD),
                                font_style: (*italic).then_some(FontStyle::Italic),
                                background_color: (*code).then_some(theme.inset_bg),
                                underline: (*underline || link.is_some()).then_some(
                                    UnderlineStyle {
                                        thickness: px(1.0),
                                        color: Some(ink),
                                        wavy: false,
                                    },
                                ),
                                strikethrough: (*strike).then_some(StrikethroughStyle {
                                    thickness: px(1.0),
                                    color: Some(ink),
                                }),
                                fade_out: None,
                            },
                        ));
                    }
                    if let Some(href) = link {
                        if let Some((prev_range, prev_href)) = link_runs.last_mut()
                            && prev_range.end == start
                            && prev_href == href
                        {
                            prev_range.end = end;
                        } else {
                            link_runs.push((start..end, href.clone()));
                        }
                    }
                }
                InlineSpan::InlineImage { .. }
                | InlineSpan::Swatch { .. }
                | InlineSpan::Badge { .. } => {}
            }
        }
        let mut el = div()
            .w_full()
            .min_w_0()
            .text_size(px(font_size))
            .line_height(relative(1.55))
            .font_weight(base_weight)
            .text_color(base_color);
        el = match align {
            Align::Center => el.text_center(),
            Align::Right => el.text_right(),
            Align::Left => el,
        };
        return el
            .child(if interactive {
                let on_link = if !link_runs.is_empty() {
                    let on_ev = on_event.clone();
                    Some(Rc::new(move |url: String, window: &mut gpui::Window, cx: &mut gpui::App| {
                        on_ev(BlockEvent::OpenExternalUrl { panel_id, url }, window, cx);
                    }) as crate::selectable::LinkClickCallback)
                } else {
                    None
                };
                SelectableText::rich(
                    bid,
                    full_text,
                    style_runs,
                    link_runs,
                    on_link,
                    selection.clone(),
                    theme.text_selection_bg,
                )
                .into_any_element()
            } else {
                full_text.into_any_element()
            })
            .into_any_element();
    }

    // Mixed inline-image / swatch / badge + text fallback: wrap every text run in `SelectableText` too!
    let mut wrap = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_y(px(2.0));
    wrap = match align {
        Align::Center => wrap.justify_center(),
        Align::Right => wrap.justify_end(),
        Align::Left => wrap,
    };

    let render_text_chip = |idx: usize,
                            text: &str,
                            bold: bool,
                            italic: bool,
                            underline: bool,
                            strike: bool,
                            code: bool,
                            color: Option<u32>,
                            link: &Option<String>|
     -> AnyElement {
        let safe_color = color.map(|c| ensure_contrast_hex(surface_bg, Some(c)));
        let ink = rgb_opt(safe_color, base_color);
        let mut el = div()
            .text_size(px(if code { font_size - 1.0 } else { font_size }))
            .line_height(relative(1.55))
            .text_color(ink)
            .font_weight(if bold {
                FontWeight::SEMIBOLD
            } else {
                base_weight
            });
        if italic {
            el = el.italic();
        }
        if underline || link.is_some() {
            el = el.underline();
        }
        if strike {
            el = el.line_through();
        }
        if code {
            el = el
                .font_family(FONT_MONO)
                .px(px(4.0))
                .rounded(px(4.0))
                .bg(theme.inset_bg);
        }
        if let Some(href) = link.clone() {
            let on_ev = on_event.clone();
            el.id(SharedString::from(format!("{bid}-lnk{idx}")))
                .when(interactive, |d| {
                    d.cursor_pointer()
                        .when(allow_hover, |d| d.hover(|s| s.opacity(0.68)))
                        .on_click(move |_, window, cx| {
                            on_ev(
                                BlockEvent::OpenExternalUrl {
                                    panel_id,
                                    url: href.clone(),
                                },
                                window,
                                cx,
                            );
                        })
                })
                .child(text.to_string())
                .into_any_element()
        } else if interactive {
            el.child(SelectableText::new(
                format!("{bid}-txt{idx}"),
                text.to_string(),
                selection.clone(),
                theme.text_selection_bg,
            ))
            .into_any_element()
        } else {
            el.child(text.to_string()).into_any_element()
        }
    };

    let mut idx = 0usize;
    while idx < spans.len() {
        match &spans[idx] {
            InlineSpan::LineBreak => {
                wrap = wrap.child(div().w_full().h(px(2.0)));
                idx += 1;
            }
            InlineSpan::InlineImage {
                hash,
                local_path,
                alt,
                width,
                height,
                link,
                failed,
                ..
            } => {
                let w = (*width as f32).clamp(14.0, 220.0);
                let h = (*height as f32).clamp(14.0, 120.0);
                let view_state = classify_image_view_state(local_path.as_deref(), *failed, alt);
                let el: AnyElement = match &view_state {
                    ImageViewState::Ready(lp) => {
                        let mut im = img(lp.clone())
                            .object_fit(ObjectFit::Contain)
                            .rounded(px(3.0));
                        if *width > 0 && *height > 0 {
                            let wf = *width as f32;
                            let hf = *height as f32;
                            let scale = (220.0 / wf).min(120.0 / hf).min(1.0);
                            im = im.w(px((wf * scale).max(14.0))).h(px((hf * scale).max(14.0)));
                        } else {
                            im = im.max_w(px(w)).max_h(px(h));
                        }
                        im.into_any_element()
                    }
                    ImageViewState::Hidden => {
                        // Record hidden state WITHOUT adding any extra child to `wrap` so prod & test trees are identical!
                        #[cfg(feature = "test-harness")]
                        crate::test_probe::record_hidden_image(panel_id, hash.clone());
                        #[cfg(not(feature = "test-harness"))]
                        let _ = hash;
                        idx += 1;
                        continue;
                    }
                    ImageViewState::Failed => div()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child(alt.clone())
                        .into_any_element(),
                    ImageViewState::Loading => div()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child(if alt.is_empty() {
                            "…".to_string()
                        } else {
                            format!("[{alt}]")
                        })
                        .into_any_element(),
                };
                #[cfg(feature = "test-harness")]
                let el = attach_image_probe(el, panel_id, hash.clone(), view_state);
                #[cfg(not(feature = "test-harness"))]
                let _ = (panel_id, hash);
                if let Some(href) = link.clone()
                    && interactive
                {
                    let on_ev = on_event.clone();
                    wrap = wrap.child(
                        div()
                            .id(SharedString::from(format!("{bid}-iimg{idx}")))
                            .cursor_pointer()
                            .on_click(move |_, window, cx| {
                                on_ev(
                                    BlockEvent::OpenExternalUrl {
                                        panel_id,
                                        url: href.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            })
                            .child(el),
                    );
                } else {
                    wrap = wrap.child(el);
                }
                idx += 1;
            }
            InlineSpan::Swatch { color } => {
                // Group each color swatch with its immediate label/quantity text runs (`■ New (19)`)
                // so line wrapping never orphans a swatch square away from its label.
                let mut item = div()
                    .flex_none()
                    .when(idx > 0, |d| d.ml(px(8.0)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .w(px(10.0))
                            .h(px(10.0))
                            .rounded(px(2.5))
                            .when(spans.len() > 1, |d| d.mr(px(4.0)))
                            .bg(rgb(*color))
                            .border_1()
                            .border_color(gpui::rgba(0x0000001c)),
                    );
                idx += 1;
                let mut paired = 0usize;
                while idx < spans.len() && paired < 2 {
                    if let InlineSpan::Text {
                        text,
                        bold,
                        italic,
                        underline,
                        strike,
                        code,
                        color,
                        link,
                    } = &spans[idx]
                        && text.chars().count() <= 24
                    {
                        item = item.child(render_text_chip(
                            idx, text, *bold, *italic, *underline, *strike, *code, *color, link,
                        ));
                        idx += 1;
                        paired += 1;
                    } else {
                        break;
                    }
                }
                wrap = wrap.child(item);
            }
            InlineSpan::Badge { text, bg, color } => {
                let safe_fg = ensure_contrast_hex(*bg, *color);
                let pill_size = if font_size > 15.0 {
                    12.0
                } else {
                    (font_size - 1.5).clamp(11.0, 12.5)
                };
                wrap = wrap.child(
                    div()
                        .flex_none()
                        .when(idx > 0, |d| d.ml(px(4.0)))
                        .px(px(7.0))
                        .py(px(1.5))
                        .rounded(px(7.0))
                        .bg(rgb(*bg))
                        .text_size(px(pill_size))
                        .line_height(relative(1.3))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(safe_fg))
                        .child(text.clone()),
                );
                idx += 1;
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
                wrap = wrap.child(render_text_chip(
                    idx, text, *bold, *italic, *underline, *strike, *code, *color, link,
                ));
                idx += 1;
            }
        }
    }
    let _ = FontStyle::Italic;
    wrap.into_any_element()
}

/// Renders `Brick::Form` (alias Select pills, editable TextLine rows w/ autocomplete, AttachmentList).
#[allow(clippy::too_many_arguments)]
pub fn render_form<F>(
    panel_id: PanelId,
    bid: String,
    fields: &[FormField],
    active_form_field: Option<&(PanelId, String)>,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    form_cursor: &SharedCursor,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    div()
        .flex_none()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .rounded(px(9.0))
        .bg(theme.inset_bg)
        .border_1()
        .border_color(theme.border_subtle)
        .children(fields.iter().enumerate().map(|(idx, field)| match field {
            FormField::Select {
                id,
                label,
                selected_value,
                options,
            } => {
                let fid = id.clone();
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(10.0))
                    .child(
                        div()
                            .w(px(86.0))
                            .flex_none()
                            .pt(px(5.0))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_muted)
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(options.iter().enumerate().map(|(oi, opt)| {
                                let is_sel = opt.value == *selected_value;
                                let fid_c = fid.clone();
                                let val = opt.value.clone();
                                let on_ev = on_event.clone();
                                let caption = match &opt.detail {
                                    Some(det) => format!("{} · {}", opt.label, det),
                                    None => opt.label.clone(),
                                };
                                div()
                                    .id(SharedString::from(format!("{bid}-sel{idx}-{oi}")))
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(if is_sel {
                                        theme.ink
                                    } else {
                                        theme.panel_focused_bg
                                    })
                                    .border_1()
                                    .border_color(if is_sel {
                                        theme.ink
                                    } else {
                                        theme.border
                                    })
                                    .text_size(px(11.5))
                                    .font_weight(if is_sel {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if is_sel {
                                        theme.ink_inverse
                                    } else {
                                        theme.ink
                                    })
                                    .when(interactive, |d| {
                                        d.cursor_pointer().on_click(move |_, window, cx| {
                                            on_ev(
                                                BlockEvent::SelectFormOption {
                                                    panel_id,
                                                    field_id: fid_c.clone(),
                                                    value: val.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                    })
                                    .child(caption)
                            })),
                    )
                    .into_any_element()
            }
            FormField::TextLine {
                id,
                label,
                value,
                placeholder,
                secret,
                read_only,
                suggestions,
            } => {
                let is_active = interactive
                    && !*read_only
                    && active_form_field
                        .is_some_and(|(pid, fid)| *pid == panel_id && fid == id);
                let fid_down = id.clone();
                let fid_caret = id.clone();
                let on_down = on_event.clone();
                let on_caret = on_event.clone();

                let display_value = if *secret && !value.is_empty() {
                    "•".repeat(value.chars().count())
                } else {
                    value.clone()
                };

                // Compute filtered contact autocomplete chips when typing in To / Cc.
                let matching_suggestions: Vec<String> = if is_active && !suggestions.is_empty() {
                    let tail = value
                        .rsplit(',')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_start_matches('?')
                        .to_ascii_lowercase();
                    if tail.is_empty() {
                        Vec::new()
                    } else {
                        suggestions
                            .iter()
                            .filter(|s| {
                                let sl = s.to_ascii_lowercase();
                                sl.contains(&tail) && sl != tail
                            })
                            .take(5)
                            .cloned()
                            .collect()
                    }
                } else {
                    Vec::new()
                };

                let mut field_col = div().w_full().min_w_0().flex().flex_col().gap(px(4.0));
                field_col = field_col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(86.0))
                                .flex_none()
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_active {
                                    theme.ink
                                } else {
                                    theme.ink_muted
                                })
                                .child(label.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("{bid}-tf{idx}")))
                                .flex_1()
                                .min_w_0()
                                .px(px(9.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .bg(theme.panel_focused_bg)
                                .border_1()
                                .border_color(if is_active {
                                    theme.border_focused
                                } else {
                                    theme.border
                                })
                                .text_size(px(13.0))
                                .text_color(if *read_only {
                                    theme.ink_secondary
                                } else {
                                    theme.ink
                                })
                                .when(interactive && !*read_only, |d| {
                                    d.cursor_text().on_mouse_down(
                                        MouseButton::Left,
                                        move |_, window, cx| {
                                            cx.stop_propagation();
                                            on_down(
                                                BlockEvent::FocusFormField {
                                                    panel_id,
                                                    field_id: fid_down.clone(),
                                                    custom_generation: 0,
                                                },
                                                window,
                                                cx,
                                            );
                                        },
                                    )
                                })
                                .child(if interactive && !*read_only {
                                    EditableText::new(
                                        format!("{bid}-tfe{idx}"),
                                        value.clone(),
                                        Some(SharedString::from(placeholder.clone())),
                                        form_cursor.clone(),
                                        is_active,
                                        theme.text_selection_bg,
                                        theme.ink,
                                        theme.ink_muted,
                                    )
                                    .masked(*secret)
                                    .on_focus(move |window, cx| {
                                        on_caret(
                                            BlockEvent::FocusFormFieldAtCaret {
                                                panel_id,
                                                field_id: fid_caret.clone(),
                                                custom_generation: 0,
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                                    .into_any_element()
                                } else if display_value.is_empty() {
                                    div()
                                        .text_color(theme.ink_muted)
                                        .child(placeholder.clone())
                                        .into_any_element()
                                } else {
                                    display_value.into_any_element()
                                }),
                        ),
                );

                if !matching_suggestions.is_empty() {
                    let fid_s = id.clone();
                    field_col = field_col.child(
                        div()
                            .pl(px(96.0))
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(5.0))
                            .children(matching_suggestions.into_iter().enumerate().map(|(si, s)| {
                                let fid_c = fid_s.clone();
                                let val_c = s.clone();
                                let on_ev = on_event.clone();
                                div()
                                    .id(SharedString::from(format!("{bid}-sug{idx}-{si}")))
                                    .px(px(7.0))
                                    .py(px(2.5))
                                    .rounded(px(5.0))
                                    .bg(theme.panel_focused_bg)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_size(px(11.0))
                                    .text_color(theme.ink_secondary)
                                    .cursor_pointer()
                                    .when(allow_hover, |d| {
                                        d.hover(|st| st.border_color(theme.border_focused))
                                    })
                                    .on_click(move |_, window, cx| {
                                        on_ev(
                                            BlockEvent::AcceptFormSuggestion {
                                                panel_id,
                                                field_id: fid_c.clone(),
                                                value: val_c.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                                    .child(s)
                            })),
                    );
                }

                field_col.into_any_element()
            }
            FormField::Toggle {
                id,
                label,
                checked,
                detail,
                read_only,
            } => {
                let fid = id.clone();
                let on_toggle = on_event.clone();
                let enabled = *checked;
                let disabled = *read_only;
                let detail_text = detail
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(if enabled { "On" } else { "Off" })
                    .to_string();
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .w(px(86.0))
                            .flex_none()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_muted)
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{bid}-tog{idx}")))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .when(interactive && !disabled, |d| {
                                d.cursor_pointer().on_click(move |_, window, cx| {
                                    on_toggle(
                                        BlockEvent::ToggleFormField {
                                            panel_id,
                                            field_id: fid.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                })
                            })
                            .child(
                                div()
                                    .w(px(34.0))
                                    .h(px(18.0))
                                    .p(px(2.0))
                                    .rounded(px(99.0))
                                    .bg(if enabled {
                                        theme.ink
                                    } else {
                                        theme.inset_bg
                                    })
                                    .border_1()
                                    .border_color(if enabled {
                                        theme.ink
                                    } else {
                                        theme.border
                                    })
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_start()
                                    .when(enabled, |d| d.justify_end())
                                    .child(
                                        div()
                                            .w(px(12.0))
                                            .h(px(12.0))
                                            .rounded(px(99.0))
                                            .bg(if enabled {
                                                theme.panel_focused_bg
                                            } else {
                                                theme.ink_muted
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(if disabled {
                                        theme.ink_muted
                                    } else if enabled {
                                        theme.ink
                                    } else {
                                        theme.ink_secondary
                                    })
                                    .child(detail_text),
                            ),
                    )
                    .into_any_element()
            }
            FormField::AttachmentList {
                label,
                items,
                can_add,
                ..
            } => {
                let on_add = on_event.clone();
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(10.0))
                    .child(
                        div()
                            .w(px(86.0))
                            .flex_none()
                            .pt(px(5.0))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink_muted)
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(items.iter().enumerate().map(|(ai, att)| {
                                let aid = att.id.clone();
                                let on_rm = on_event.clone();
                                div()
                                    .px(px(8.0))
                                    .py(px(3.5))
                                    .rounded(px(6.0))
                                    .bg(theme.panel_focused_bg)
                                    .border_1()
                                    .border_color(theme.border)
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(11.5))
                                    .text_color(theme.ink)
                                    .child(format!(
                                        "{} · {}",
                                        att.filename,
                                        format_bytes(att.size_bytes)
                                    ))
                                    .when(interactive && att.removable, |d| {
                                        d.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "{bid}-arm{idx}-{ai}"
                                                )))
                                                .px(px(3.0))
                                                .text_color(theme.ink_muted)
                                                .cursor_pointer()
                                                .when(allow_hover, |h| {
                                                    h.hover(|s| s.text_color(theme.alert))
                                                })
                                                .on_click(move |_, window, cx| {
                                                    on_rm(
                                                        BlockEvent::RemoveDraftAttachment {
                                                            panel_id,
                                                            attachment_id: aid.clone(),
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                })
                                                .child("×"),
                                        )
                                    })
                            }))
                            .when(interactive && *can_add, |d| {
                                d.child(
                                    div()
                                        .id(SharedString::from(format!("{bid}-addatt{idx}")))
                                        .px(px(8.0))
                                        .py(px(3.5))
                                        .rounded(px(6.0))
                                        .bg(theme.panel_focused_bg)
                                        .border_1()
                                        .border_color(theme.border_preview)
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.ink)
                                        .cursor_pointer()
                                        .when(allow_hover, |h| {
                                            h.hover(|s| s.border_color(theme.border_focused))
                                        })
                                        .on_click(move |_, window, cx| {
                                            on_add(
                                                BlockEvent::TriggerPanelAction {
                                                    panel_id,
                                                    action_id: "draft.attach".into(),
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                        .child("+ Attach"),
                                )
                            }),
                    )
                    .into_any_element()
            }
        }))
        .into_any_element()
}

/// Renders received email attachment download/open chips inside a `FeedEntry`.
#[allow(clippy::too_many_arguments)]
pub fn render_attachments_strip<F>(
    panel_id: PanelId,
    message_id: String,
    bid: String,
    attachments: &[AttachmentChip],
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    div()
        .w_full()
        .min_w_0()
        .pt(px(6.0))
        .border_t_1()
        .border_color(theme.border_subtle)
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(6.0))
        .children(attachments.iter().enumerate().map(|(i, att)| {
            let mid = message_id.clone();
            let aid = att.id.clone();
            let on_ev = on_event.clone();
            let icon = if att.downloaded { "↗" } else { "↓" };
            div()
                .id(SharedString::from(format!("{bid}-att{i}")))
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(theme.panel_focused_bg)
                .border_1()
                .border_color(theme.border)
                .text_size(px(11.5))
                .text_color(theme.ink)
                .when(interactive, |d| {
                    d.cursor_pointer()
                        .when(allow_hover, |h| h.hover(|s| s.border_color(theme.border_focused)))
                        .on_click(move |_, window, cx| {
                            on_ev(
                                BlockEvent::ClickAttachment {
                                    panel_id,
                                    message_id: mid.clone(),
                                    attachment_id: aid.clone(),
                                },
                                window,
                                cx,
                            );
                        })
                })
                .child(format!(
                    "{} · {} {}",
                    att.filename,
                    format_bytes(att.size_bytes),
                    icon
                ))
        }))
        .into_any_element()
}

/// Strictly monochrome native inline `<video>` and `<audio>` renderer (`docs/RSS_SPEC.md` §5.3).
/// Video frames render through GPUI's native `img(Arc<RenderImage>)` pipeline so Overview zoom
/// scales live video cleanly on GPU with zero floating `AVPlayerLayer` overlays.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_media_block<F>(
    panel_id: PanelId,
    bid: String,
    media_id: &str,
    kind: MediaKind,
    src_url: &str,
    poster_local_path: Option<&str>,
    width: Option<u16>,
    height: Option<u16>,
    autoplay: bool,
    muted: bool,
    looping: bool,
    fallback_label: &str,
    panel_width_px: f32,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    snapshot: Option<&MediaViewSnapshot>,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let default_snap = MediaViewSnapshot {
        status: MediaStatus::Idle,
        position_ms: 0,
        duration_ms: None,
        muted,
        frame: None,
    };
    let snap = snapshot.unwrap_or(&default_snap);

    let fallback_text = if fallback_label.trim().is_empty() {
        match kind {
            MediaKind::Video => "Open video ↗".to_string(),
            MediaKind::Audio => "Open audio ↗".to_string(),
        }
    } else {
        fallback_label.to_string()
    };

    // Error / unsupported fallback strip with Retry + clickable external URL fallback.
    if let MediaStatus::Failed(ref err_msg) = snap.status {
        let mid_retry = media_id.to_string();
        let url_retry = src_url.to_string();
        let url_ext = src_url.to_string();
        let on_ev_retry = on_event.clone();
        let on_ev_ext = on_event.clone();
        return div()
            .id(SharedString::from(format!("{bid}-media-err")))
            .w_full()
            .min_w_0()
            .px(px(12.0))
            .py(px(9.0))
            .rounded(px(6.0))
            .bg(theme.inset_bg)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(theme.ink_secondary)
                    .child(format!("Media unavailable · {err_msg}")),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("{bid}-media-retry")))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.panel_focused_bg)
                            .text_size(px(11.5))
                            .text_color(theme.ink)
                            .when(interactive, |d| {
                                d.cursor_pointer()
                                    .when(allow_hover, |h| {
                                        h.hover(|s| s.border_color(theme.border_focused))
                                    })
                                    .on_click(move |_, window, cx| {
                                        on_ev_retry(
                                            BlockEvent::MediaTogglePlay {
                                                panel_id,
                                                media_id: mid_retry.clone(),
                                                kind,
                                                src_url: url_retry.clone(),
                                                muted,
                                                looping,
                                                autoplay,
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                            })
                            .child("Retry"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{bid}-media-ext-err")))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(theme.border_focused)
                            .bg(theme.panel_focused_bg)
                            .text_size(px(11.5))
                            .text_color(theme.ink)
                            .when(interactive, |d| {
                                d.cursor_pointer().on_click(move |_, window, cx| {
                                    on_ev_ext(
                                        BlockEvent::OpenExternalUrl {
                                            panel_id,
                                            url: url_ext.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                })
                            })
                            .child(fallback_text),
                    ),
            )
            .into_any_element();
    }

    let is_playing = matches!(snap.status, MediaStatus::Playing);
    let is_loading = matches!(snap.status, MediaStatus::Loading);
    let play_glyph = if is_loading {
        "…"
    } else if is_playing {
        "❚❚"
    } else {
        "▶"
    };
    let progress_frac = match snap.duration_ms {
        Some(dur) if dur > 0 => (snap.position_ms as f32 / dur as f32).clamp(0.0, 1.0),
        _ => 0.0,
    };
    let time_label = match snap.duration_ms {
        Some(dur) if dur > 0 => format!(
            "{} / {}",
            format_media_time(snap.position_ms),
            format_media_time(dur)
        ),
        _ if is_loading => "Loading…".to_string(),
        _ if snap.position_ms > 0 => format_media_time(snap.position_ms),
        _ => match kind {
            MediaKind::Video => "Video".to_string(),
            MediaKind::Audio => "Audio".to_string(),
        },
    };

    let mid_play = media_id.to_string();
    let url_play = src_url.to_string();
    let on_ev_play = on_event.clone();

    let mid_seek = media_id.to_string();
    let on_ev_seek = on_event.clone();
    let track_bounds = Rc::new(Cell::new((0.0_f32, 1.0_f32)));
    let track_bounds_canvas = track_bounds.clone();

    let mid_mute = media_id.to_string();
    let on_ev_mute = on_event.clone();

    let url_open = src_url.to_string();
    let on_ev_open = on_event.clone();

    let transport = div()
        .w_full()
        .min_w_0()
        .h(px(32.0))
        .px(px(10.0))
        .bg(theme.inset_bg)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .id(SharedString::from(format!("{bid}-media-play")))
                .flex_none()
                .w(px(24.0))
                .h(px(22.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.panel_focused_bg)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.5))
                .text_color(theme.ink)
                .when(interactive, |d| {
                    d.cursor_pointer()
                        .when(allow_hover, |h| {
                            h.hover(|s| s.border_color(theme.border_focused))
                        })
                        .on_click(move |_, window, cx| {
                            on_ev_play(
                                BlockEvent::MediaTogglePlay {
                                    panel_id,
                                    media_id: mid_play.clone(),
                                    kind,
                                    src_url: url_play.clone(),
                                    muted,
                                    looping,
                                    autoplay,
                                },
                                window,
                                cx,
                            );
                        })
                })
                .child(play_glyph),
        )
        .child(
            div()
                .id(SharedString::from(format!("{bid}-media-track")))
                .relative()
                .flex_1()
                .min_w(px(48.0))
                .h(px(18.0))
                .flex()
                .items_center()
                .when(interactive && snap.duration_ms.is_some(), |d| {
                    d.cursor_pointer().on_mouse_down(
                        MouseButton::Left,
                        move |ev, window, cx| {
                            let (left, width) = track_bounds.get();
                            if width > 1.0 {
                                let x: f32 = ev.position.x.into();
                                let frac = ((x - left) / width).clamp(0.0, 1.0);
                                on_ev_seek(
                                    BlockEvent::MediaSeek {
                                        panel_id,
                                        media_id: mid_seek.clone(),
                                        fraction: frac,
                                    },
                                    window,
                                    cx,
                                );
                            }
                        },
                    )
                })
                .child(
                    div()
                        .w_full()
                        .h(px(2.0))
                        .bg(theme.border)
                        .overflow_hidden()
                        .child(
                            div()
                                .h(px(2.0))
                                .w(relative(progress_frac))
                                .bg(theme.ink),
                        ),
                )
                .child(
                    canvas(
                        move |bounds, _window, _cx| {
                            let x: f32 = bounds.origin.x.into();
                            let w: f32 = bounds.size.width.into();
                            track_bounds_canvas.set((x, w));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
        .child(
            div()
                .flex_none()
                .font_family(FONT_MONO)
                .text_size(px(10.5))
                .text_color(theme.ink_secondary)
                .child(time_label),
        )
        .child(
            div()
                .id(SharedString::from(format!("{bid}-media-mute")))
                .flex_none()
                .px(px(5.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .text_size(px(10.5))
                .text_color(if snap.muted {
                    theme.ink_muted
                } else {
                    theme.ink_secondary
                })
                .when(interactive, |d| {
                    d.cursor_pointer()
                        .when(allow_hover, |h| h.hover(|s| s.text_color(theme.ink)))
                        .on_click(move |_, window, cx| {
                            on_ev_mute(
                                BlockEvent::MediaToggleMute {
                                    panel_id,
                                    media_id: mid_mute.clone(),
                                    default_muted: muted,
                                },
                                window,
                                cx,
                            );
                        })
                })
                .child(if snap.muted { "muted" } else { "audio" }),
        )
        .child(
            div()
                .id(SharedString::from(format!("{bid}-media-ext")))
                .flex_none()
                .px(px(5.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .text_size(px(11.0))
                .text_color(theme.ink_secondary)
                .when(interactive, |d| {
                    d.cursor_pointer()
                        .when(allow_hover, |h| h.hover(|s| s.text_color(theme.ink)))
                        .on_click(move |_, window, cx| {
                            on_ev_open(
                                BlockEvent::OpenExternalUrl {
                                    panel_id,
                                    url: url_open.clone(),
                                },
                                window,
                                cx,
                            );
                        })
                })
                .child("↗"),
        );

    let mid_vis = media_id.to_string();
    let vis_observer = move || {
        let mid_c = mid_vis.clone();
        canvas(
            move |bounds, window, cx| {
                let clip = window.content_mask().bounds;
                let inter = bounds.intersect(&clip);
                let bh: f32 = bounds.size.height.into();
                let bw: f32 = bounds.size.width.into();
                let ih: f32 = inter.size.height.into();
                let iw: f32 = inter.size.width.into();
                if bh > 1.0
                    && bw > 1.0
                    && (ih / bh) >= 0.5
                    && (iw / bw) >= 0.5
                    && let Some(vis) = cx.try_global::<MediaVisibilityGlobal>()
                {
                    vis.visible
                        .borrow_mut()
                        .insert(MediaKey::new(panel_id, mid_c.clone()));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    };

    if kind == MediaKind::Audio {
        return div()
            .id(SharedString::from(format!("{bid}-audio")))
            .relative()
            .w_full()
            .min_w_0()
            .rounded(px(6.0))
            .overflow_hidden()
            .border_1()
            .border_color(theme.border)
            .child(transport)
            .when(interactive, |d| d.child(vis_observer()))
            .into_any_element();
    }

    // Video block: aspect-preserved native surface (max height 320px) + attached monochrome transport.
    let box_w = panel_width_px.clamp(160.0, 620.0);
    let aspect = match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w as f32 / h as f32).clamp(0.5, 2.5),
        _ => 16.0 / 9.0,
    };
    let box_h = (box_w / aspect).clamp(120.0, 320.0);

    let mid_surface = media_id.to_string();
    let url_surface = src_url.to_string();
    let on_ev_surface = on_event.clone();

    let mut stage = div()
        .id(SharedString::from(format!("{bid}-video-stage")))
        .relative()
        .w_full()
        .h(px(box_h))
        .bg(theme.inset_bg)
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .when(interactive, |d| {
            d.cursor_pointer().on_click(move |_, window, cx| {
                on_ev_surface(
                    BlockEvent::MediaTogglePlay {
                        panel_id,
                        media_id: mid_surface.clone(),
                        kind,
                        src_url: url_surface.clone(),
                        muted,
                        looping,
                        autoplay,
                    },
                    window,
                    cx,
                );
            })
        });

    if let Some(ref frame) = snap.frame {
        stage = stage.child(
            img(frame.clone())
                .w_full()
                .h_full()
                .object_fit(ObjectFit::Contain),
        );
    } else if let Some(poster) = poster_local_path
        && !poster.is_empty()
    {
        stage = stage.child(
            img(PathBuf::from(poster))
                .w_full()
                .h_full()
                .object_fit(ObjectFit::Contain),
        );
    }

    if !is_playing {
        stage = stage.child(
            div()
                .absolute()
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(999.0))
                .bg(theme.panel_focused_bg)
                .border_1()
                .border_color(theme.border_focused)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.ink)
                .child(if is_loading {
                    "Loading…"
                } else {
                    "▶ Play"
                }),
        );
    }

    div()
        .id(SharedString::from(format!("{bid}-video")))
        .relative()
        .w_full()
        .min_w_0()
        .rounded(px(6.0))
        .overflow_hidden()
        .border_1()
        .border_color(theme.border)
        .flex()
        .flex_col()
        .child(stage)
        .child(
            div()
                .w_full()
                .border_t_1()
                .border_color(theme.border)
                .child(transport),
        )
        .when(interactive, |d| d.child(vis_observer()))
        .into_any_element()
}
