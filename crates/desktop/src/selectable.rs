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

/// Multi-line wrapped GPUI text element with built-in mouse selection.
pub struct SelectableText {
    block_id: String,
    text: SharedString,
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
        let block_id = block_id.into();
        let text: SharedString = text.into();
        let styled = StyledText::new(text.clone());
        Self {
            block_id,
            text,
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
        if let Some(range) = highlight_range {
            styled = styled.with_highlights(vec![(
                range,
                HighlightStyle {
                    background_color: Some(self.highlight_bg),
                    ..Default::default()
                },
            )]);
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

        // Mouse up ends active drag.
        {
            let selection = self.selection.clone();
            let block_id = self.block_id.clone();
            window.on_mouse_event(move |_event: &MouseUpEvent, phase, _window, _cx| {
                if phase == DispatchPhase::Bubble {
                    let mut sel = selection.borrow_mut();
                    if sel.dragging && sel.active_block.as_deref() == Some(&block_id) {
                        sel.dragging = false;
                    }
                }
            });
        }

        self.styled
            .paint(None, inspector_id, bounds, state, &mut (), window, cx);
    }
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
}
