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
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, SharedString, StyledText, Window,
};

#[derive(Default, Clone, Debug)]
pub struct TextSelectionState {
    pub active_block: Option<String>,
    pub anchor: usize,
    pub head: usize,
    pub dragging: bool,
    pub selected_text: String,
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
    type PrepaintState = Hitbox;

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
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_cursor_style(CursorStyle::IBeam, hitbox);

        let layout = self.styled.layout().clone();
        let current_view = window.current_view();

        // Mouse down inside this text block starts selection (or word/block select on multi-click).
        {
            let hitbox = hitbox.clone();
            let layout = layout.clone();
            let selection = self.selection.clone();
            let block_id = self.block_id.clone();
            let text = self.text.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hitbox.is_hovered(window)
                {
                    let raw_idx = match layout.index_for_position(event.position) {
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
                    } else if event.click_count == 2 {
                        let word = word_bounds_at(&text, idx);
                        sel.active_block = Some(block_id.clone());
                        sel.anchor = word.start;
                        sel.head = word.end;
                        sel.dragging = false;
                        sel.selected_text = text[word].to_string();
                    } else if event.modifiers.shift && sel.active_block.as_deref() == Some(&block_id) {
                        sel.anchor = clamp_char_boundary(&text, sel.anchor);
                        sel.head = idx;
                        sel.dragging = true;
                        let s = sel.anchor.min(sel.head);
                        let e = sel.anchor.max(sel.head);
                        sel.selected_text = text[s..e].to_string();
                    } else {
                        sel.active_block = Some(block_id.clone());
                        sel.anchor = idx;
                        sel.head = idx;
                        sel.dragging = true;
                        sel.selected_text.clear();
                    }
                    cx.notify(current_view);
                }
            });
        }

        // Dragging updates the head byte index even if cursor exits the tight text box.
        {
            let layout = layout.clone();
            let selection = self.selection.clone();
            let block_id = self.block_id.clone();
            let text = self.text.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase == DispatchPhase::Bubble && event.dragging() {
                    let mut sel = selection.borrow_mut();
                    if sel.dragging && sel.active_block.as_deref() == Some(&block_id) {
                        let raw_idx = match layout.index_for_position(event.position) {
                            Ok(i) | Err(i) => i,
                        };
                        let idx = clamp_char_boundary(&text, raw_idx);
                        sel.anchor = clamp_char_boundary(&text, sel.anchor);
                        if sel.head != idx {
                            sel.head = idx;
                            let s = sel.anchor.min(sel.head);
                            let e = sel.anchor.max(sel.head);
                            sel.selected_text = text[s..e].to_string();
                            cx.notify(current_view);
                        }
                    }
                }
            });
        }

        // Mouse up ends active drag, and activates a link if clicked cleanly without dragging.
        {
            let hitbox = hitbox.clone();
            let layout = layout.clone();
            let selection = self.selection.clone();
            let block_id = self.block_id.clone();
            let text = self.text.clone();
            let link_runs = self.link_runs.clone();
            let on_link = self.on_link.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    let mut clicked_link: Option<String> = None;
                    {
                        let mut sel = selection.borrow_mut();
                        if sel.dragging && sel.active_block.as_deref() == Some(&block_id) {
                            sel.dragging = false;
                            if sel.anchor == sel.head
                                && !link_runs.is_empty()
                                && hitbox.is_hovered(window)
                            {
                                let raw_idx = match layout.index_for_position(event.position) {
                                    Ok(i) | Err(i) => i,
                                };
                                let idx = clamp_char_boundary(&text, raw_idx);
                                if let Some((_, href)) =
                                    link_runs.iter().find(|(r, _)| idx >= r.start && idx < r.end)
                                {
                                    clicked_link = Some(href.clone());
                                }
                            }
                        }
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
}
