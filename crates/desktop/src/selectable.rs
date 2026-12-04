//! Default-selectable multi-line text element for Superapp v2.
//!
//! All headings, prose paragraphs, metadata values, code/SQL views, and timeline
//! bodies render through `SelectableText` so text across every panel is selectable
//! by default (click-drag, double-click word, triple-click block, Cmd+C copy).

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, CursorStyle, DispatchPhase, Element, ElementId, GlobalElementId, HighlightStyle,
    Hitbox, HitboxBehavior, Hsla, InspectorElementId, IntoElement, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString, StyledText,
    TextAlign, TextLayout, Window, WrapBoundary, WrappedLineLayout, point, px, size,
};

#[derive(Default, Clone, Debug)]
pub struct TextSelectionState {
    pub active_block: Option<String>,
    pub anchor: usize,
    pub head: usize,
    pub dragging: bool,
    pub selected_text: String,
    pub pressed_link: Option<String>,
}

impl TextSelectionState {
    pub fn range_for(&self, block_id: &str, text_len: usize) -> Option<Range<usize>> {
        if self.active_block.as_deref() != Some(block_id) {
            return None;
        }
        let start = self.anchor.min(self.head).min(text_len);
        let end = self.anchor.max(self.head).min(text_len);
        if start < end { Some(start..end) } else { None }
    }

    pub fn clear(&mut self) {
        self.active_block = None;
        self.anchor = 0;
        self.head = 0;
        self.dragging = false;
        self.selected_text.clear();
        self.pressed_link = None;
    }
}

pub type SharedSelection = Rc<RefCell<TextSelectionState>>;

pub type LinkClickCallback = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Multi-line wrapped GPUI text element with built-in mouse selection and optional
/// rich inline styling (`HighlightStyle` runs) + click-without-drag link activation.
pub struct SelectableText {
    block_id: String,
    text: SharedString,
    base_highlights: Vec<(Range<usize>, HighlightStyle)>,
    link_runs: Vec<(Range<usize>, String)>,
    on_link: Option<LinkClickCallback>,
    styled: StyledText,
    selection: SharedSelection,
    highlight_bg: Hsla,
}

impl SelectableText {
    pub fn new(
        block_id: impl Into<String>,
        text: impl Into<SharedString>,
        selection: SharedSelection,
        highlight_bg: Hsla,
    ) -> Self {
        Self::rich(block_id, text, Vec::new(), Vec::new(), None, selection, highlight_bg)
    }

    pub fn rich(
        block_id: impl Into<String>,
        text: impl Into<SharedString>,
        base_highlights: Vec<(Range<usize>, HighlightStyle)>,
        link_runs: Vec<(Range<usize>, String)>,
        on_link: Option<LinkClickCallback>,
        selection: SharedSelection,
        highlight_bg: Hsla,
    ) -> Self {
        let block_id = block_id.into();
        let text: SharedString = text.into();
        let styled = StyledText::new(text.clone());
        Self {
            block_id,
            text,
            base_highlights,
            link_runs,
            on_link,
            styled,
            selection,
            highlight_bg,
        }
    }
}

impl IntoElement for SelectableText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SelectableText {
    type RequestLayoutState = ();
    type PrepaintState = (Hitbox, Rc<Vec<(Hitbox, String)>>);

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(SharedString::from(self.block_id.clone())))
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let highlight_range = self
            .selection
            .borrow()
            .range_for(&self.block_id, self.text.len())
            .map(|r| clamp_char_boundary(&self.text, r.start)..clamp_char_boundary(&self.text, r.end))
            .filter(|r| r.start < r.end);

        let mut styled = StyledText::new(self.text.clone());
        let merged = merge_highlights(
            &self.base_highlights,
            highlight_range,
            self.highlight_bg,
            self.text.len(),
        );
        if !merged.is_empty() {
            styled = styled.with_highlights(merged);
        }
        self.styled = styled;
        self.styled.request_layout(None, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.styled
            .prepaint(None, inspector_id, bounds, state, window, cx);
        let text_hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let mut link_hitboxes = Vec::new();
        if !self.link_runs.is_empty() && self.on_link.is_some() {
            let layout = self.styled.layout();
            let text_align = window.text_style().text_align;
            for (rect, href) in link_segment_bounds(&self.text, layout, text_align, &self.link_runs)
            {
                let hb = window.insert_hitbox(rect, HitboxBehavior::Normal);
                link_hitboxes.push((hb, href));
            }
        }
        (text_hitbox, Rc::new(link_hitboxes))
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (text_hitbox, link_hitboxes) = prepaint;
        window.set_cursor_style(CursorStyle::IBeam, text_hitbox);

        // Show pointing-hand cursor over inline links unless the user is actively drag-selecting.
        let is_drag_selecting = {
            let sel = self.selection.borrow();
            sel.dragging && sel.anchor != sel.head
        };
        let show_link_pointer = !is_drag_selecting;
        if show_link_pointer {
            for (link_hb, _) in link_hitboxes.iter() {
                window.set_cursor_style(CursorStyle::PointingHand, link_hb);
            }
        }

        #[cfg(feature = "test-harness")]
        if !link_hitboxes.is_empty()
            && let Some(probe) = cx.try_global::<crate::test_probe::DesktopTestProbe>()
        {
            let clip = window.content_mask().bounds;
            for (link_hb, href) in link_hitboxes.iter() {
                probe.record_selectable_link(
                    self.block_id.clone(),
                    href.clone(),
                    link_hb.bounds,
                    clip,
                    show_link_pointer,
                );
            }
        }

        let layout = self.styled.layout().clone();
        let text_align = window.text_style().text_align;
        let current_view = window.current_view();

        // Mouse down inside this text block starts selection (or word/block select on multi-click).
        {
            let hitbox = text_hitbox.clone();
            let link_hitboxes = Rc::clone(link_hitboxes);
            let layout = layout.clone();
            let selection = self.selection.clone();
            let block_id = self.block_id.clone();
            let text = self.text.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hitbox.is_hovered(window)
                {
                    let raw_idx = match index_for_aligned_position(
                        &text,
                        &layout,
                        text_align,
                        event.position,
                    ) {
                        Ok(i) | Err(i) => i,
                    };
                    let idx = clamp_char_boundary(&text, raw_idx);
                    let mut sel = selection.borrow_mut();

                    if event.click_count >= 3 {
                        sel.active_block = Some(block_id.clone());
                        sel.anchor = 0;
                        sel.head = text.len();
                        sel.dragging = false;
                        sel.selected_text = text.to_string();
                        sel.pressed_link = None;
                    } else if event.click_count == 2 {
                        let word = word_bounds_at(&text, idx);
                        sel.active_block = Some(block_id.clone());
                        sel.anchor = word.start;
                        sel.head = word.end;
                        sel.dragging = false;
                        sel.selected_text = text[word].to_string();
                        sel.pressed_link = None;
                    } else if event.modifiers.shift && sel.active_block.as_deref() == Some(&block_id) {
                        sel.anchor = clamp_char_boundary(&text, sel.anchor);
                        sel.head = idx;
                        sel.dragging = true;
                        let s = sel.anchor.min(sel.head);
                        let e = sel.anchor.max(sel.head);
                        sel.selected_text = text[s..e].to_string();
                        sel.pressed_link = None;
                    } else {
                        sel.active_block = Some(block_id.clone());
                        sel.anchor = idx;
                        sel.head = idx;
                        sel.dragging = true;
                        sel.selected_text.clear();
                        // Record the exact link hovered at MouseDown (without stopping propagation,
                        // so parent panels still receive focus and user-interaction updates, while
                        // deferring camera pan until MouseUp and guarding against streaming shifts).
                        sel.pressed_link = link_hitboxes
                            .iter()
                            .find(|(hb, _)| hb.is_hovered(window))
                            .map(|(_, href)| href.clone());
                    }
                    cx.notify(current_view);
                }
            });
        }

        // Dragging updates the head byte index even if cursor exits the tight text box.
        // Also recovers stale `dragging` state (e.g., if the active block unmounts mid-drag when
        // a streaming turn finalizes, or if another handler swallows MouseUp) so link
        // `PointingHand` cursors across all blocks never stay stuck on `IBeam`.
        {
            let layout = layout.clone();
            let selection = self.selection.clone();
            let block_id = self.block_id.clone();
            let text = self.text.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase == DispatchPhase::Bubble {
                    if event.dragging() {
                        let mut sel = selection.borrow_mut();
                        if sel.dragging && sel.active_block.as_deref() == Some(&block_id) {
                            let raw_idx = match index_for_aligned_position(
                                &text,
                                &layout,
                                text_align,
                                event.position,
                            ) {
                                Ok(i) | Err(i) => i,
                            };
                            let idx = clamp_char_boundary(&text, raw_idx);
                            sel.anchor = clamp_char_boundary(&text, sel.anchor);
                            if sel.head != idx {
                                sel.head = idx;
                                let s = sel.anchor.min(sel.head);
                                let e = sel.anchor.max(sel.head);
                                sel.selected_text = text[s..e].to_string();
                                sel.pressed_link = None;
                                cx.notify(current_view);
                            }
                        }
                    } else {
                        let mut sel = selection.borrow_mut();
                        if sel.dragging || sel.pressed_link.is_some() {
                            sel.dragging = false;
                            sel.pressed_link = None;
                            cx.notify(current_view);
                        }
                    }
                }
            });
        }

        // Mouse up ends active drag (including macOS Ctrl+Left-Up remapped to Right), and activates
        // a link only when a clean Left click releases over the same link that was pressed.
        {
            let hitbox = text_hitbox.clone();
            let link_hitboxes = Rc::clone(link_hitboxes);
            let selection = self.selection.clone();
            let block_id = self.block_id.clone();
            let on_link = self.on_link.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && matches!(event.button, MouseButton::Left | MouseButton::Right)
                {
                    let mut clicked_link: Option<String> = None;
                    let mut should_notify = false;
                    {
                        let mut sel = selection.borrow_mut();
                        if sel.dragging && sel.active_block.as_deref() == Some(&block_id) {
                            let had_selection = sel.anchor != sel.head;
                            sel.dragging = false;
                            let pressed_link = sel.pressed_link.take();
                            // Always repaint when an active drag transitions to released so link
                            // cursors restore everywhere and any deferred camera pan flushes even
                            // if a link press dragged away and back to the original anchor.
                            should_notify = true;
                            if event.button == MouseButton::Left
                                && !had_selection
                                && hitbox.is_hovered(window)
                                && let Some(pressed) = pressed_link
                                && link_hitboxes
                                    .iter()
                                    .any(|(hb, href)| hb.is_hovered(window) && href == &pressed)
                            {
                                clicked_link = Some(pressed);
                            }
                        }
                    }
                    if should_notify {
                        cx.notify(current_view);
                    }
                    if let (Some(href), Some(cb)) = (clicked_link, on_link.as_ref()) {
                        cb(href, window, cx);
                    }
                }
            });
        }

        self.styled
            .paint(None, inspector_id, bounds, state, &mut (), window, cx);
    }
}

fn subline_x_range(wrapped: &WrappedLineLayout, sub_ix: usize) -> (Pixels, Pixels) {
    let unwrapped = &wrapped.unwrapped_layout;
    let boundaries = &wrapped.wrap_boundaries;
    let start_x = if sub_ix == 0 {
        px(0.0)
    } else if let Some(b) = boundaries.get(sub_ix - 1)
        && let Some(glyph) = unwrapped
            .runs
            .get(b.run_ix)
            .and_then(|r| r.glyphs.get(b.glyph_ix))
    {
        glyph.position.x
    } else {
        unwrapped.width
    };
    let end_x = if let Some(b) = boundaries.get(sub_ix)
        && let Some(glyph) = unwrapped
            .runs
            .get(b.run_ix)
            .and_then(|r| r.glyphs.get(b.glyph_ix))
    {
        glyph.position.x
    } else {
        unwrapped.width
    };
    (start_x, end_x)
}

fn aligned_x_offset(bounds_width: Pixels, sub_width: Pixels, text_align: TextAlign) -> Pixels {
    match text_align {
        TextAlign::Left => px(0.0),
        TextAlign::Center => (bounds_width - sub_width) * 0.5,
        TextAlign::Right => bounds_width - sub_width,
    }
}

/// Scans visual-order glyphs on a single wrapped subline and coalesces contiguous glyphs that
/// belong to the same inline link run into pixel-exact hitboxes. Walking shaped visual glyphs
/// (rather than `LineLayout::x_for_index`) handles LTR, RTL (Hebrew/Arabic), mixed bidi, split
/// bidi runs, combining diacritics, emojis, and wrapped lines identically to GPUI's painter.
#[allow(clippy::too_many_arguments)]
fn emit_subline_link_segments(
    para_start: usize,
    sub_glyphs: &[(usize, Pixels)],
    sub_start_x: Pixels,
    sub_end_x: Pixels,
    sub_y: Pixels,
    line_height: Pixels,
    bounds: Bounds<Pixels>,
    text_align: TextAlign,
    link_runs: &[(Range<usize>, String)],
    out: &mut Vec<(Bounds<Pixels>, String)>,
) {
    let sub_width = (sub_end_x - sub_start_x).max(px(0.0));
    if sub_width <= px(0.0) || sub_glyphs.is_empty() {
        return;
    }
    let sub_origin_x = bounds.origin.x + aligned_x_offset(bounds.size.width, sub_width, text_align);
    let mut active: Option<(usize, Pixels, Pixels)> = None;

    let flush = |active: &mut Option<(usize, Pixels, Pixels)>,
                 out: &mut Vec<(Bounds<Pixels>, String)>| {
        if let Some((lix, x0, x1)) = active.take()
            && x1 > x0
        {
            out.push((
                Bounds {
                    origin: point(sub_origin_x + x0, sub_y),
                    size: size(x1 - x0, line_height),
                },
                link_runs[lix].1.clone(),
            ));
        }
    };

    for &(glyph_idx, glyph_x) in sub_glyphs {
        let abs_idx = para_start + glyph_idx;
        let link_ix = link_runs
            .iter()
            .position(|(r, _)| abs_idx >= r.start && abs_idx < r.end);
        if let Some(lix) = link_ix {
            let next_x = sub_glyphs
                .iter()
                .filter_map(|&(_, nx)| (nx > glyph_x).then_some(nx))
                .fold(sub_end_x, Pixels::min);
            let gx0 = (glyph_x - sub_start_x).clamp(px(0.0), sub_width);
            let gx1 = (next_x - sub_start_x).clamp(px(0.0), sub_width);
            if gx1 > gx0 {
                match &mut active {
                    Some((cur_lix, cur_x0, cur_x1)) if *cur_lix == lix => {
                        *cur_x0 = (*cur_x0).min(gx0);
                        *cur_x1 = (*cur_x1).max(gx1);
                    }
                    _ => {
                        flush(&mut active, out);
                        active = Some((lix, gx0, gx1));
                    }
                }
            }
        } else {
            flush(&mut active, out);
        }
    }
    flush(&mut active, out);
}

/// Computes exact visual rectangles for every wrapped/multiline inline link segment, matching
/// GPUI's `TextAlign` and visual glyph painting geometry (including RTL and mixed bidi) so hover
/// cursors and click hit-testing align pixel-for-pixel.
fn link_segment_bounds(
    text: &str,
    layout: &TextLayout,
    text_align: TextAlign,
    link_runs: &[(Range<usize>, String)],
) -> Vec<(Bounds<Pixels>, String)> {
    let bounds = layout.bounds();
    let line_height = layout.line_height();
    let mut para_start = 0usize;
    let mut para_y = bounds.origin.y;
    let mut out = Vec::new();
    let mut sub_glyphs: Vec<(usize, Pixels)> = Vec::new();

    for para in text.split('\n') {
        let para_end = para_start + para.len();
        let Some(wrapped) = layout.line_layout_for_index(para_start) else {
            break;
        };
        let has_overlap = link_runs
            .iter()
            .any(|(r, _)| r.start < para_end && r.end > para_start);
        if has_overlap {
            let unwrapped = &wrapped.unwrapped_layout;
            let mut wraps = wrapped.wrap_boundaries.iter().peekable();
            let mut sub_ix = 0usize;
            let mut sub_start_x = px(0.0);
            sub_glyphs.clear();

            for (run_ix, run) in unwrapped.runs.iter().enumerate() {
                for (glyph_ix, glyph) in run.glyphs.iter().enumerate() {
                    if wraps.peek() == Some(&&WrapBoundary { run_ix, glyph_ix }) {
                        wraps.next();
                        let sub_y = para_y + line_height * (sub_ix as f32);
                        emit_subline_link_segments(
                            para_start,
                            &sub_glyphs,
                            sub_start_x,
                            glyph.position.x,
                            sub_y,
                            line_height,
                            bounds,
                            text_align,
                            link_runs,
                            &mut out,
                        );
                        sub_ix += 1;
                        sub_start_x = glyph.position.x;
                        sub_glyphs.clear();
                    }
                    sub_glyphs.push((glyph.index, glyph.position.x));
                }
            }
            let sub_y = para_y + line_height * (sub_ix as f32);
            emit_subline_link_segments(
                para_start,
                &sub_glyphs,
                sub_start_x,
                unwrapped.width,
                sub_y,
                line_height,
                bounds,
                text_align,
                link_runs,
                &mut out,
            );
        }
        para_y += wrapped.size(line_height).height;
        para_start = para_end + 1;
    }

    out
}

/// Maps a visual mouse position into a text byte index while accounting for `TextAlign`
/// (`Center` / `Right`), which GPUI's `TextLayout::index_for_position` does not adjust for.
fn index_for_aligned_position(
    text: &str,
    layout: &TextLayout,
    text_align: TextAlign,
    position: Point<Pixels>,
) -> Result<usize, usize> {
    if text_align == TextAlign::Left {
        return layout.index_for_position(position);
    }
    let bounds = layout.bounds();
    if position.y < bounds.top() {
        return Err(0);
    }
    let line_height = layout.line_height();
    let mut para_start = 0usize;
    let mut para_y = bounds.origin.y;
    for para in text.split('\n') {
        let Some(wrapped) = layout.line_layout_for_index(para_start) else {
            break;
        };
        let para_bottom = para_y + wrapped.size(line_height).height;
        if position.y > para_bottom {
            para_y = para_bottom;
            para_start += para.len() + 1;
            continue;
        }
        let subline_count = wrapped.wrap_boundaries.len() + 1;
        let sub_ix = (((position.y - para_y) / line_height).floor().max(0.0) as usize)
            .min(subline_count.saturating_sub(1));
        let (sub_start_x, sub_end_x) = subline_x_range(&wrapped, sub_ix);
        let sub_width = (sub_end_x - sub_start_x).max(px(0.0));
        let dx = aligned_x_offset(bounds.size.width, sub_width, text_align);
        return layout.index_for_position(point(position.x - dx, position.y));
    }
    Err(text.len())
}

/// Merges sorted non-overlapping `base` highlight runs with an optional active selection
/// range into strictly sorted, non-overlapping runs suitable for `StyledText::with_highlights`.
fn merge_highlights(
    base: &[(Range<usize>, HighlightStyle)],
    sel_range: Option<Range<usize>>,
    sel_bg: Hsla,
    text_len: usize,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let Some(sel) = sel_range.filter(|r| r.start < r.end && r.end <= text_len) else {
        return base.to_vec();
    };
    if base.is_empty() {
        return vec![(
            sel,
            HighlightStyle {
                background_color: Some(sel_bg),
                ..Default::default()
            },
        )];
    }
    let mut pts = Vec::with_capacity(base.len() * 2 + 2);
    pts.push(sel.start);
    pts.push(sel.end);
    for (r, _) in base {
        let s = r.start.min(text_len);
        let e = r.end.min(text_len);
        if s < e {
            pts.push(s);
            pts.push(e);
        }
    }
    pts.sort_unstable();
    pts.dedup();

    let mut out = Vec::with_capacity(pts.len());
    for pair in pts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a >= b {
            continue;
        }
        let base_st = base
            .iter()
            .find(|(r, _)| r.start <= a && r.end >= b)
            .map(|(_, st)| *st);
        let in_sel = a >= sel.start && b <= sel.end;
        if let Some(mut st) = base_st {
            if in_sel {
                st.background_color = Some(sel_bg);
            }
            out.push((a..b, st));
        } else if in_sel {
            out.push((
                a..b,
                HighlightStyle {
                    background_color: Some(sel_bg),
                    ..Default::default()
                },
            ));
        }
    }
    out
}

fn clamp_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn word_bounds_at(text: &str, index: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let idx = clamp_char_boundary(text, index.min(text.len().saturating_sub(1)));
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-' || c == '.';

    let mut start = idx;
    for (i, c) in text[..idx].char_indices().rev() {
        if is_word(c) {
            start = i;
        } else {
            break;
        }
    }
    let mut end = idx;
    for (i, c) in text[idx..].char_indices() {
        if is_word(c) {
            end = idx + i + c.len_utf8();
        } else {
            break;
        }
    }
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_char_boundary_handles_multibyte_utf8_and_shrunk_text() {
        let s = "hello ▏ café";
        // Byte index inside the 3-byte `▏` cursor char (starts at 6, ends at 9)
        assert_eq!(clamp_char_boundary(s, 7), 6);
        assert_eq!(clamp_char_boundary(s, 8), 6);
        assert_eq!(clamp_char_boundary(s, 9), 9);
        // Past end of shrunk text
        assert_eq!(clamp_char_boundary("hi", 42), 2);
        assert_eq!(clamp_char_boundary("", 5), 0);
    }

    #[test]
    fn word_bounds_handles_empty_and_unicode() {
        assert_eq!(word_bounds_at("", 0), 0..0);
        let s = "alpha café_123 beta";
        let b = word_bounds_at(s, 8);
        assert_eq!(&s[b], "café_123");
    }

    #[test]
    fn merge_highlights_splits_overlapping_styled_and_selection_ranges_cleanly() {
        let sel_bg = gpui::hsla(0.6, 0.8, 0.5, 0.3);
        let base = vec![
            (
                0..5,
                HighlightStyle {
                    font_weight: Some(gpui::FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            ),
            (
                8..14,
                HighlightStyle {
                    font_style: Some(gpui::FontStyle::Italic),
                    ..Default::default()
                },
            ),
        ];
        let merged = merge_highlights(&base, Some(3..10), sel_bg, 16);
        assert_eq!(merged.len(), 5);
        assert_eq!(merged[0].0, 0..3);
        assert_eq!(merged[0].1.background_color, None);
        assert_eq!(merged[0].1.font_weight, Some(gpui::FontWeight::SEMIBOLD));
        assert_eq!(merged[1].0, 3..5);
        assert_eq!(merged[1].1.background_color, Some(sel_bg));
        assert_eq!(merged[1].1.font_weight, Some(gpui::FontWeight::SEMIBOLD));
        assert_eq!(merged[2].0, 5..8);
        assert_eq!(merged[2].1.background_color, Some(sel_bg));
        assert_eq!(merged[3].0, 8..10);
        assert_eq!(merged[3].1.background_color, Some(sel_bg));
        assert_eq!(merged[3].1.font_style, Some(gpui::FontStyle::Italic));
        assert_eq!(merged[4].0, 10..14);
        assert_eq!(merged[4].1.background_color, None);
        assert_eq!(merged[4].1.font_style, Some(gpui::FontStyle::Italic));
    }

    #[test]
    fn emit_subline_link_segments_handles_rtl_and_split_bidi_visual_glyph_order() {
        // Simulated RTL Hebrew line `אבג קישור דהו` (24 UTF-8 bytes) shaped in visual L-to-R order:
        // logical bytes: `אבג ` = 0..7, `קישור` = 7..17 (link), ` דהו` = 17..24.
        let visual_glyphs = [
            (22usize, px(0.0)),  // ו
            (20, px(6.0)),       // ה
            (18, px(13.0)),      // ד
            (17, px(20.0)),      // ' '
            (15, px(25.0)),      // ר (link)
            (13, px(30.0)),      // ו (link)
            (11, px(35.0)),      // ש (link)
            (9, px(41.0)),       // י (link)
            (7, px(46.0)),       // ק (link)
            (6, px(52.0)),       // ' '
            (4, px(57.0)),       // ג
            (2, px(63.0)),       // ב
            (0, px(69.0)),       // א
        ];
        let link_runs = vec![(7..17, "https://example.com/rtl".to_string())];
        let mut out = Vec::new();
        emit_subline_link_segments(
            0,
            &visual_glyphs,
            px(0.0),
            px(76.0),
            px(10.0),
            px(20.0),
            Bounds {
                origin: point(px(100.0), px(10.0)),
                size: size(px(300.0), px(20.0)),
            },
            TextAlign::Left,
            &link_runs,
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1, "https://example.com/rtl");
        assert_eq!(out[0].0.origin, point(px(125.0), px(10.0)));
        assert_eq!(out[0].0.size, size(px(27.0), px(20.0)));

        // Order-independent check: logical-order RTL glyphs (decreasing x) produce identical bounds.
        let mut logical_glyphs = visual_glyphs;
        logical_glyphs.reverse();
        let mut logical_out = Vec::new();
        emit_subline_link_segments(
            0,
            &logical_glyphs,
            px(0.0),
            px(76.0),
            px(10.0),
            px(20.0),
            Bounds {
                origin: point(px(100.0), px(10.0)),
                size: size(px(300.0), px(20.0)),
            },
            TextAlign::Left,
            &link_runs,
            &mut logical_out,
        );
        assert_eq!(logical_out, out);

        // Disjoint visual runs for a single bidi link emit two rects without bridging non-link text.
        let split_glyphs = [
            (0usize, px(0.0)),
            (2, px(10.0)),
            (10, px(20.0)), // non-link middle visually
            (4, px(30.0)),
            (6, px(40.0)),
        ];
        let split_runs = vec![(0..8, "https://example.com/bidi".to_string())];
        let mut split_out = Vec::new();
        emit_subline_link_segments(
            0,
            &split_glyphs,
            px(0.0),
            px(50.0),
            px(0.0),
            px(18.0),
            Bounds {
                origin: point(px(0.0), px(0.0)),
                size: size(px(200.0), px(18.0)),
            },
            TextAlign::Left,
            &split_runs,
            &mut split_out,
        );
        assert_eq!(split_out.len(), 2);
        assert_eq!(split_out[0].0.origin.x, px(0.0));
        assert_eq!(split_out[0].0.size.width, px(20.0));
        assert_eq!(split_out[1].0.origin.x, px(30.0));
        assert_eq!(split_out[1].0.size.width, px(20.0));
    }
}
