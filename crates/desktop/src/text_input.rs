//! Native macOS text input engine (`TextCursorState`, `apply_macos_text_key`)
//! and GPUI `EditableText` element with real caret painting, selection highlights,
//! mouse click/drag placement, and complete Cocoa / Emacs keyboard bindings
//! (`Cmd+A/C/X/V`, `Cmd+Arrows/Backspace/Delete`, `Opt+Arrows/Backspace/Delete`,
//! `Ctrl+A/E/B/F/P/N/H/D/K/U/W/T/O/Y`, `Shift` selection, `Home`/`End`).

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, CursorStyle, DispatchPhase, Element, ElementId, FontStyle, FontWeight,
    GlobalElementId, HighlightStyle, Hitbox, HitboxBehavior, Hsla, InspectorElementId, IntoElement,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollHandle,
    SharedString, StyledText, Window, fill, point, px, size,
};
use superapp_core::{SourceStyle, SourceStyleSpan};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextCursorState {
    pub anchor: usize,
    pub head: usize,
    pub goal_col: Option<usize>,
    pub dragging: bool,
}

impl TextCursorState {
    pub fn clamp(&mut self, text: &str) {
        self.anchor = clamp_char_boundary(text, self.anchor);
        self.head = clamp_char_boundary(text, self.head);
    }

    pub fn move_to_end(&mut self, text: &str) {
        let len = text.len();
        self.anchor = len;
        self.head = len;
        self.goal_col = None;
        self.dragging = false;
    }

    pub fn select_all(&mut self, text: &str) {
        self.anchor = 0;
        self.head = text.len();
        self.goal_col = None;
        self.dragging = false;
    }

    pub fn collapse_to_clamped(&mut self, text: &str) {
        self.head = clamp_char_boundary(text, self.head);
        self.anchor = self.head;
        self.goal_col = None;
        self.dragging = false;
    }

    pub fn selection_range(&self, text: &str) -> Range<usize> {
        let a = clamp_char_boundary(text, self.anchor);
        let h = clamp_char_boundary(text, self.head);
        a.min(h)..a.max(h)
    }

    pub fn has_selection(&self, text: &str) -> bool {
        let r = self.selection_range(text);
        r.start < r.end
    }

    pub fn selected_text<'a>(&self, text: &'a str) -> &'a str {
        let r = self.selection_range(text);
        &text[r]
    }
}

pub type SharedCursor = Rc<RefCell<TextCursorState>>;

pub struct TextKeyInput<'a> {
    pub key: &'a str,
    pub key_char: Option<&'a str>,
    pub cmd: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub multiline: bool,
    pub tab_inserts_literal: bool,
    pub clipboard_text: Option<&'a str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextEditOutcome {
    pub handled: bool,
    pub text_changed: bool,
    pub copy_to_clipboard: Option<String>,
}

pub fn sanitize_single_line_paste(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else if !ch.is_control() {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

/// Applies all standard macOS Cocoa / Emacs text editing shortcuts to `(text, cursor, kill_ring)`.
/// Returns `handled = false` for non-text shell shortcuts (e.g. `Cmd+Z`, `Cmd+S`, `Cmd+Enter`,
/// `Cmd+W`, `Cmd+K`, `Esc`, and single-line `Up`/`Down`/`Tab`/`Enter`) so the caller handles them.
pub fn apply_macos_text_key(
    text: &mut String,
    cursor: &mut TextCursorState,
    kill_ring: &mut String,
    input: TextKeyInput<'_>,
) -> TextEditOutcome {
    cursor.clamp(text);
    let mut out = TextEditOutcome::default();

    let move_to = |cursor: &mut TextCursorState, target: usize, extend: bool, keep_goal: bool| {
        cursor.head = target;
        if !extend {
            cursor.anchor = target;
        }
        if !keep_goal {
            cursor.goal_col = None;
        }
    };

    let replace_selection = |text: &mut String, cursor: &mut TextCursorState, insert: &str| -> bool {
        let range = cursor.selection_range(text);
        if range.start == range.end && insert.is_empty() {
            return false;
        }
        text.replace_range(range.clone(), insert);
        let next = range.start + insert.len();
        cursor.anchor = next;
        cursor.head = next;
        cursor.goal_col = None;
        true
    };

    let delete_range = |text: &mut String,
                        cursor: &mut TextCursorState,
                        kill_ring: &mut String,
                        range: Range<usize>,
                        save_kill: bool|
     -> bool {
        if range.start >= range.end {
            return false;
        }
        if save_kill {
            *kill_ring = text[range.clone()].to_string();
        }
        text.replace_range(range.clone(), "");
        cursor.anchor = range.start;
        cursor.head = range.start;
        cursor.goal_col = None;
        true
    };

    // 1. Command shortcuts (text-input-owned only; shell Cmd shortcuts return handled = false)
    if input.cmd && !input.ctrl {
        match input.key {
            "a" if !input.alt && !input.shift => {
                cursor.anchor = 0;
                cursor.head = text.len();
                cursor.goal_col = None;
                out.handled = true;
                return out;
            }
            "c" if !input.alt && !input.shift => {
                if cursor.has_selection(text) {
                    out.copy_to_clipboard = Some(cursor.selected_text(text).to_string());
                }
                out.handled = true;
                return out;
            }
            "x" if !input.alt && !input.shift => {
                if cursor.has_selection(text) {
                    let r = cursor.selection_range(text);
                    out.copy_to_clipboard = Some(text[r.clone()].to_string());
                    out.text_changed = delete_range(text, cursor, kill_ring, r, false);
                }
                out.handled = true;
                return out;
            }
            "v" if !input.alt && !input.shift => {
                if let Some(raw) = input.clipboard_text {
                    let cleaned = if input.multiline {
                        raw.replace("\r\n", "\n").replace('\r', "\n")
                    } else {
                        sanitize_single_line_paste(raw)
                    };
                    out.text_changed = replace_selection(text, cursor, &cleaned);
                }
                out.handled = true;
                return out;
            }
            "left" if !input.alt => {
                let base = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).start
                } else {
                    cursor.head
                };
                let target = if input.multiline {
                    line_start(text, base)
                } else {
                    0
                };
                move_to(cursor, target, input.shift, false);
                out.handled = true;
                return out;
            }
            "right" if !input.alt => {
                let base = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).end
                } else {
                    cursor.head
                };
                let target = if input.multiline {
                    line_end(text, base)
                } else {
                    text.len()
                };
                move_to(cursor, target, input.shift, false);
                out.handled = true;
                return out;
            }
            "up" if !input.alt => {
                move_to(cursor, 0, input.shift, false);
                out.handled = true;
                return out;
            }
            "down" if !input.alt => {
                move_to(cursor, text.len(), input.shift, false);
                out.handled = true;
                return out;
            }
            "backspace" if !input.alt => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    let ls = line_start(text, cursor.head);
                    if ls < cursor.head {
                        ls..cursor.head
                    } else if cursor.head > 0 {
                        prev_char_boundary(text, cursor.head)..cursor.head
                    } else {
                        0..0
                    }
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, true);
                out.handled = true;
                return out;
            }
            "delete" if !input.alt => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    let le = line_end(text, cursor.head);
                    if cursor.head < le {
                        cursor.head..le
                    } else if cursor.head < text.len() {
                        cursor.head..next_char_boundary(text, cursor.head)
                    } else {
                        0..0
                    }
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, true);
                out.handled = true;
                return out;
            }
            _ => return out,
        }
    }

    // 2. macOS Cocoa / Emacs Control shortcuts (`Ctrl+A/E/B/F/P/N/H/D/K/U/W/T/O/Y`)
    if input.ctrl && !input.cmd && !input.alt {
        match input.key {
            "a" => {
                let base = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).start
                } else {
                    cursor.head
                };
                let target = if input.multiline {
                    line_start(text, base)
                } else {
                    0
                };
                move_to(cursor, target, input.shift, false);
                out.handled = true;
                return out;
            }
            "e" => {
                let base = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).end
                } else {
                    cursor.head
                };
                let target = if input.multiline {
                    line_end(text, base)
                } else {
                    text.len()
                };
                move_to(cursor, target, input.shift, false);
                out.handled = true;
                return out;
            }
            "b" => {
                let target = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).start
                } else {
                    prev_char_boundary(text, cursor.head)
                };
                move_to(cursor, target, input.shift, false);
                out.handled = true;
                return out;
            }
            "f" => {
                let target = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).end
                } else {
                    next_char_boundary(text, cursor.head)
                };
                move_to(cursor, target, input.shift, false);
                out.handled = true;
                return out;
            }
            "p" if input.multiline => {
                let base = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).start
                } else {
                    cursor.head
                };
                let target = move_vertical(text, base, -1, &mut cursor.goal_col);
                move_to(cursor, target, input.shift, true);
                out.handled = true;
                return out;
            }
            "n" if input.multiline => {
                let base = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).end
                } else {
                    cursor.head
                };
                let target = move_vertical(text, base, 1, &mut cursor.goal_col);
                move_to(cursor, target, input.shift, true);
                out.handled = true;
                return out;
            }
            "h" => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    prev_char_boundary(text, cursor.head)..cursor.head
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, false);
                out.handled = true;
                return out;
            }
            "d" => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    cursor.head..next_char_boundary(text, cursor.head)
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, false);
                out.handled = true;
                return out;
            }
            "k" => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    let le = line_end(text, cursor.head);
                    if cursor.head < le {
                        cursor.head..le
                    } else if cursor.head < text.len() {
                        // Cocoa `deleteToEndOfParagraph:` removes the trailing newline when already at EOL.
                        cursor.head..next_char_boundary(text, cursor.head)
                    } else {
                        0..0
                    }
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, true);
                out.handled = true;
                return out;
            }
            "u" => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    line_start(text, cursor.head)..cursor.head
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, true);
                out.handled = true;
                return out;
            }
            "w" => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    prev_word_boundary(text, cursor.head)..cursor.head
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, true);
                out.handled = true;
                return out;
            }
            "y" => {
                if !kill_ring.is_empty() {
                    let yanked = if input.multiline {
                        kill_ring.clone()
                    } else {
                        sanitize_single_line_paste(kill_ring)
                    };
                    out.text_changed = replace_selection(text, cursor, &yanked);
                }
                out.handled = true;
                return out;
            }
            "t" => {
                out.text_changed = transpose_chars(text, cursor);
                out.handled = true;
                return out;
            }
            "o" if input.multiline => {
                let pos = cursor.selection_range(text).start;
                out.text_changed = replace_selection(text, cursor, "\n");
                // Cocoa `insertNewlineIgnoringFieldEditor:` / Emacs `open-line` keeps caret before `\n`.
                cursor.anchor = pos;
                cursor.head = pos;
                out.handled = true;
                return out;
            }
            "j" | "m" if input.multiline => {
                out.text_changed = replace_selection(text, cursor, "\n");
                out.handled = true;
                return out;
            }
            _ => return out,
        }
    }

    // 3. Option (Alt) word & paragraph shortcuts
    if input.alt && !input.cmd && !input.ctrl {
        match input.key {
            "left" => {
                let base = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).start
                } else {
                    cursor.head
                };
                let target = prev_word_boundary(text, base);
                move_to(cursor, target, input.shift, false);
                out.handled = true;
                return out;
            }
            "right" => {
                let base = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).end
                } else {
                    cursor.head
                };
                let target = next_word_boundary(text, base);
                move_to(cursor, target, input.shift, false);
                out.handled = true;
                return out;
            }
            "up" => {
                let target = if input.multiline {
                    prev_paragraph_start(text, cursor.head)
                } else {
                    0
                };
                move_to(cursor, target, input.shift, false);
                out.handled = true;
                return out;
            }
            "down" => {
                let target = if input.multiline {
                    next_paragraph_end(text, cursor.head)
                } else {
                    text.len()
                };
                move_to(cursor, target, input.shift, false);
                out.handled = true;
                return out;
            }
            "backspace" => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    prev_word_boundary(text, cursor.head)..cursor.head
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, false);
                out.handled = true;
                return out;
            }
            "delete" => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    cursor.head..next_word_boundary(text, cursor.head)
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, false);
                out.handled = true;
                return out;
            }
            _ => {
                // Allow Option-typed printable characters (e.g. `Opt+Shift+-` -> `—`, accented chars)
                if let Some(ch) = input.key_char
                    && !ch.is_empty()
                    && !ch.chars().any(|c| c.is_control())
                {
                    out.text_changed = replace_selection(text, cursor, ch);
                    out.handled = true;
                }
                return out;
            }
        }
    }

    // 4. Plain / Shift navigation, deletion, and character input
    if !input.cmd && !input.ctrl && !input.alt {
        match input.key {
            "left" => {
                let target = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).start
                } else {
                    prev_char_boundary(text, cursor.head)
                };
                move_to(cursor, target, input.shift, false);
                out.handled = true;
            }
            "right" => {
                let target = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).end
                } else {
                    next_char_boundary(text, cursor.head)
                };
                move_to(cursor, target, input.shift, false);
                out.handled = true;
            }
            "up" if input.multiline => {
                let base = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).start
                } else {
                    cursor.head
                };
                let target = move_vertical(text, base, -1, &mut cursor.goal_col);
                move_to(cursor, target, input.shift, true);
                out.handled = true;
            }
            "down" if input.multiline => {
                let base = if !input.shift && cursor.has_selection(text) {
                    cursor.selection_range(text).end
                } else {
                    cursor.head
                };
                let target = move_vertical(text, base, 1, &mut cursor.goal_col);
                move_to(cursor, target, input.shift, true);
                out.handled = true;
            }
            "home" => {
                move_to(cursor, 0, input.shift, false);
                out.handled = true;
            }
            "end" => {
                move_to(cursor, text.len(), input.shift, false);
                out.handled = true;
            }
            "backspace" => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    prev_char_boundary(text, cursor.head)..cursor.head
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, false);
                out.handled = true;
            }
            "delete" => {
                let r = if cursor.has_selection(text) {
                    cursor.selection_range(text)
                } else {
                    cursor.head..next_char_boundary(text, cursor.head)
                };
                out.text_changed = delete_range(text, cursor, kill_ring, r, false);
                out.handled = true;
            }
            "enter" if input.multiline => {
                out.text_changed = replace_selection(text, cursor, "\n");
                out.handled = true;
            }
            "tab" if input.multiline => {
                let ins = if input.tab_inserts_literal { "\t" } else { "  " };
                out.text_changed = replace_selection(text, cursor, ins);
                out.handled = true;
            }
            "space" => {
                out.text_changed = replace_selection(text, cursor, " ");
                out.handled = true;
            }
            _ => {
                if let Some(ch) = input.key_char
                    && !ch.is_empty()
                    && !ch.chars().any(|c| c.is_control())
                {
                    out.text_changed = replace_selection(text, cursor, ch);
                    out.handled = true;
                }
            }
        }
    }

    out
}

// =============================================================================
// GPUI EditableText Element (Real Painted Caret + Selection + Mouse Placement)
// =============================================================================

type FocusCallback = Rc<dyn Fn(&mut Window, &mut App)>;

const MASK_BULLET: &str = "•";
const TAB_STOP_COLS: usize = 4;

fn expand_tabs_for_display(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    let mut col = 0usize;
    for ch in raw.chars() {
        if ch == '\t' {
            let spaces = TAB_STOP_COLS - (col % TAB_STOP_COLS);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else if ch == '\n' {
            out.push('\n');
            col = 0;
        } else {
            out.push(ch);
            col += 1;
        }
    }
    out
}

fn raw_to_display_byte(raw: &str, raw_idx: usize, masked: bool) -> usize {
    let clamped = clamp_char_boundary(raw, raw_idx);
    if masked {
        return raw[..clamped].chars().count() * MASK_BULLET.len();
    }
    if !raw.contains('\t') {
        return clamped;
    }
    let mut disp = 0usize;
    let mut col = 0usize;
    for (i, ch) in raw.char_indices() {
        if i >= clamped {
            break;
        }
        if ch == '\t' {
            let spaces = TAB_STOP_COLS - (col % TAB_STOP_COLS);
            disp += spaces;
            col += spaces;
        } else if ch == '\n' {
            disp += 1;
            col = 0;
        } else {
            disp += ch.len_utf8();
            col += 1;
        }
    }
    disp
}

fn display_to_raw_byte(raw: &str, display_idx: usize, masked: bool) -> usize {
    if masked {
        let char_offset = (display_idx + MASK_BULLET.len() / 2) / MASK_BULLET.len();
        return raw
            .char_indices()
            .nth(char_offset)
            .map(|(byte_idx, _)| byte_idx)
            .unwrap_or(raw.len());
    }
    if !raw.contains('\t') {
        return clamp_char_boundary(raw, display_idx);
    }
    let mut disp = 0usize;
    let mut col = 0usize;
    for (i, ch) in raw.char_indices() {
        if disp >= display_idx {
            return i;
        }
        if ch == '\t' {
            let spaces = TAB_STOP_COLS - (col % TAB_STOP_COLS);
            let next_disp = disp + spaces;
            if display_idx < next_disp {
                // Snap to left/right edge of the tab stop based on midpoint.
                return if display_idx - disp < spaces.div_ceil(2) {
                    i
                } else {
                    i + 1
                };
            }
            disp = next_disp;
            col += spaces;
        } else if ch == '\n' {
            disp += 1;
            col = 0;
        } else {
            let len = ch.len_utf8();
            disp += len;
            col += 1;
        }
    }
    raw.len()
}

/// Projects sorted raw-byte `SourceStyleSpan`s into display-byte ranges in a single O(N + S log S)
/// pass (or O(S) when `raw` contains no `\t`), avoiding quadratic rescanning on large tabbed notes.
fn project_style_spans_to_display(
    raw: &str,
    display_len: usize,
    style_spans: &[SourceStyleSpan],
) -> Vec<(Range<usize>, SourceStyle)> {
    if style_spans.is_empty() {
        return Vec::new();
    }
    if !raw.contains('\t') {
        return style_spans
            .iter()
            .filter_map(|s| {
                let start = s.start.min(raw.len()).min(display_len);
                let end = s.end.min(raw.len()).min(display_len);
                (start < end).then_some((start..end, s.style))
            })
            .collect();
    }

    let mut endpoints: Vec<usize> = Vec::with_capacity(style_spans.len() * 2);
    for s in style_spans {
        if s.start < s.end && s.start < raw.len() {
            endpoints.push(s.start);
            endpoints.push(s.end.min(raw.len()));
        }
    }
    if endpoints.is_empty() {
        return Vec::new();
    }
    endpoints.sort_unstable();
    endpoints.dedup();

    let mut mapped: Vec<usize> = vec![display_len; endpoints.len()];
    let mut ep = 0usize;
    let mut disp = 0usize;
    let mut col = 0usize;
    for (i, ch) in raw.char_indices() {
        while ep < endpoints.len() && endpoints[ep] <= i {
            mapped[ep] = disp.min(display_len);
            ep += 1;
        }
        if ep >= endpoints.len() {
            break;
        }
        if ch == '\t' {
            let spaces = TAB_STOP_COLS - (col % TAB_STOP_COLS);
            disp += spaces;
            col += spaces;
        } else if ch == '\n' {
            disp += 1;
            col = 0;
        } else {
            disp += ch.len_utf8();
            col += 1;
        }
    }
    while ep < endpoints.len() {
        mapped[ep] = disp.min(display_len);
        ep += 1;
    }

    let lookup = |raw_idx: usize| -> usize {
        match endpoints.binary_search(&raw_idx) {
            Ok(idx) => mapped[idx],
            Err(idx) => mapped.get(idx).copied().unwrap_or(display_len),
        }
    };

    style_spans
        .iter()
        .filter_map(|s| {
            if s.start >= s.end || s.start >= raw.len() {
                return None;
            }
            let ds = lookup(s.start);
            let de = lookup(s.end.min(raw.len()));
            (ds < de).then_some((ds..de, s.style))
        })
        .collect()
}

fn merge_style_and_selection_highlights(
    raw: &str,
    display_len: usize,
    masked: bool,
    style_spans: &[SourceStyleSpan],
    selection_disp: Option<Range<usize>>,
    dim_color: Hsla,
    selection_bg: Hsla,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let projected: Vec<(Range<usize>, SourceStyle)> = if masked || style_spans.is_empty() {
        Vec::new()
    } else {
        project_style_spans_to_display(raw, display_len, style_spans)
    };

    if projected.is_empty() {
        if let Some(sel) = selection_disp
            && sel.start < sel.end
        {
            return vec![(
                sel,
                HighlightStyle {
                    background_color: Some(selection_bg),
                    ..Default::default()
                },
            )];
        }
        return Vec::new();
    }

    let mut points: Vec<usize> = Vec::with_capacity(projected.len() * 2 + 2);
    for (r, _) in &projected {
        points.push(r.start);
        points.push(r.end);
    }
    if let Some(ref sel) = selection_disp
        && sel.start < sel.end
    {
        points.push(sel.start);
        points.push(sel.end);
    }
    points.sort_unstable();
    points.dedup();

    let mut runs = Vec::new();
    let mut span_idx = 0usize;
    for w in points.windows(2) {
        let a = w[0];
        let b = w[1];
        if a >= b {
            continue;
        }
        while span_idx < projected.len() && projected[span_idx].0.end <= a {
            span_idx += 1;
        }
        let style = projected
            .get(span_idx)
            .filter(|(r, _)| r.start <= a && r.end >= b)
            .map(|(_, st)| *st)
            .unwrap_or_default();
        let selected = selection_disp
            .as_ref()
            .is_some_and(|sel| sel.start <= a && sel.end >= b);
        if style.is_plain() && !selected {
            continue;
        }
        let hl = HighlightStyle {
            color: style.dim.then_some(dim_color),
            font_weight: style.bold.then_some(FontWeight::BOLD),
            font_style: style.italic.then_some(FontStyle::Italic),
            background_color: selected.then_some(selection_bg),
            ..Default::default()
        };
        runs.push((a..b, hl));
    }
    runs
}

/// Interactive GPUI text element for editable multiline bodies (`Editor`) and
/// single-line inputs (`Filter`, `Launcher`) with real painted caret, monochrome
/// selection highlight, optional CommonMark source spans, 4-col tab stops,
/// caret-following auto-scroll, and click/drag/double-click/triple-click placement.
pub struct EditableText {
    block_id: String,
    text: SharedString,
    placeholder: Option<SharedString>,
    styled: StyledText,
    cursor: SharedCursor,
    show_caret: bool,
    masked: bool,
    style_spans: Vec<SourceStyleSpan>,
    dim_color: Hsla,
    highlight_bg: Hsla,
    caret_color: Hsla,
    placeholder_color: Hsla,
    scroll_follow: Option<(ScrollHandle, u64, Rc<Cell<u64>>)>,
    on_focus: Option<FocusCallback>,
}

impl EditableText {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        block_id: impl Into<String>,
        text: impl Into<SharedString>,
        placeholder: Option<SharedString>,
        cursor: SharedCursor,
        show_caret: bool,
        highlight_bg: Hsla,
        caret_color: Hsla,
        placeholder_color: Hsla,
    ) -> Self {
        let block_id = block_id.into();
        let text: SharedString = text.into();
        let display = if text.is_empty() {
            placeholder.clone().unwrap_or_else(|| " ".into())
        } else {
            text.clone()
        };
        Self {
            block_id,
            text,
            placeholder,
            styled: StyledText::new(display),
            cursor,
            show_caret,
            masked: false,
            style_spans: Vec::new(),
            dim_color: placeholder_color,
            highlight_bg,
            caret_color,
            placeholder_color,
            scroll_follow: None,
            on_focus: None,
        }
    }

    /// Masks rendered glyphs with `•` while keeping cursor byte offsets aligned with raw `text`.
    pub fn masked(mut self, masked: bool) -> Self {
        self.masked = masked;
        self
    }

    /// Applies monochrome CommonMark source spans (`bold`, `italic`, `dim`) merged with selection.
    pub fn style_spans(mut self, spans: Vec<SourceStyleSpan>, dim_color: Hsla) -> Self {
        self.style_spans = spans;
        self.dim_color = dim_color;
        self
    }

    /// Scrolls `scroll` smoothly when `desired_epoch != applied_epoch.get()` so keyboard caret
    /// movement stays in view without fighting manual trackpad scrolling.
    pub fn caret_autoscroll(
        mut self,
        scroll: ScrollHandle,
        desired_epoch: u64,
        applied_epoch: Rc<Cell<u64>>,
    ) -> Self {
        self.scroll_follow = Some((scroll, desired_epoch, applied_epoch));
        self
    }

    pub fn on_focus(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_focus = Some(Rc::new(f));
        self
    }
}

impl IntoElement for EditableText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for EditableText {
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
        if self.text.is_empty() {
            let ph = self.placeholder.clone().unwrap_or_else(|| " ".into());
            let ph_len = ph.len();
            let mut styled = StyledText::new(ph);
            if self.placeholder.is_some() && ph_len > 0 {
                styled = styled.with_highlights(vec![(
                    0..ph_len,
                    HighlightStyle {
                        color: Some(self.placeholder_color),
                        ..Default::default()
                    },
                )]);
            }
            self.styled = styled;
        } else {
            let display: SharedString = if self.masked {
                MASK_BULLET.repeat(self.text.chars().count()).into()
            } else if self.text.contains('\t') {
                expand_tabs_for_display(&self.text).into()
            } else {
                self.text.clone()
            };
            let display_len = display.len();
            let sel_disp = if self.show_caret {
                let raw_range = self.cursor.borrow().selection_range(&self.text);
                if raw_range.start < raw_range.end {
                    let disp_start = raw_to_display_byte(&self.text, raw_range.start, self.masked);
                    let disp_end = raw_to_display_byte(&self.text, raw_range.end, self.masked);
                    (disp_start < disp_end).then_some(disp_start..disp_end)
                } else {
                    None
                }
            } else {
                None
            };
            let runs = merge_style_and_selection_highlights(
                &self.text,
                display_len,
                self.masked,
                &self.style_spans,
                sel_disp,
                self.dim_color,
                self.highlight_bg,
            );
            let mut styled = StyledText::new(display);
            if !runs.is_empty() {
                styled = styled.with_highlights(runs);
            }
            self.styled = styled;
        }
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

        // Mouse down: place caret or select word/line/all, and notify focus owner.
        {
            let hitbox = hitbox.clone();
            let layout = layout.clone();
            let cursor = self.cursor.clone();
            let text = self.text.clone();
            let masked = self.masked;
            let on_focus = self.on_focus.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hitbox.is_hovered(window)
                {
                    let idx = if text.is_empty() {
                        0
                    } else {
                        let raw = match layout.index_for_position(event.position) {
                            Ok(i) | Err(i) => i,
                        };
                        display_to_raw_byte(&text, raw, masked)
                    };

                    {
                        let mut cur = cursor.borrow_mut();
                        cur.goal_col = None;
                        if event.click_count >= 4 || (masked && event.click_count >= 2) {
                            cur.anchor = 0;
                            cur.head = text.len();
                            cur.dragging = false;
                        } else if event.click_count == 3 {
                            cur.anchor = line_start(&text, idx);
                            cur.head = line_end(&text, idx);
                            cur.dragging = false;
                        } else if event.click_count == 2 {
                            let word = word_bounds_at(&text, idx);
                            cur.anchor = word.start;
                            cur.head = word.end;
                            cur.dragging = false;
                        } else if event.modifiers.shift {
                            cur.anchor = clamp_char_boundary(&text, cur.anchor);
                            cur.head = idx;
                            cur.dragging = true;
                        } else {
                            cur.anchor = idx;
                            cur.head = idx;
                            cur.dragging = true;
                        }
                    }

                    if let Some(cb) = &on_focus {
                        cb(window, cx);
                    }
                    cx.stop_propagation();
                    cx.notify(current_view);
                }
            });
        }

        // Mouse drag: extend selection smoothly.
        {
            let layout = layout.clone();
            let cursor = self.cursor.clone();
            let text = self.text.clone();
            let masked = self.masked;
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase == DispatchPhase::Bubble && event.dragging() {
                    let mut cur = cursor.borrow_mut();
                    if cur.dragging {
                        let idx = if text.is_empty() {
                            0
                        } else {
                            let raw = match layout.index_for_position(event.position) {
                                Ok(i) | Err(i) => i,
                            };
                            display_to_raw_byte(&text, raw, masked)
                        };
                        cur.anchor = clamp_char_boundary(&text, cur.anchor);
                        if cur.head != idx {
                            cur.head = idx;
                            cur.goal_col = None;
                            cx.notify(current_view);
                        }
                    }
                }
            });
        }

        // Mouse up: end active drag.
        {
            let cursor = self.cursor.clone();
            window.on_mouse_event(move |_event: &MouseUpEvent, phase, _window, _cx| {
                if phase == DispatchPhase::Bubble {
                    let mut cur = cursor.borrow_mut();
                    if cur.dragging {
                        cur.dragging = false;
                    }
                }
            });
        }

        self.styled
            .paint(None, inspector_id, bounds, state, &mut (), window, cx);

        // Paint crisp 1.5px monochrome caret when active and selection is collapsed, and
        // smoothly auto-scroll the host scroll container when keyboard movement changed caret epoch.
        if self.show_caret {
            let cur = self.cursor.borrow();
            let sel = cur.selection_range(&self.text);
            let lh = layout.line_height();
            let head_pos = if self.text.is_empty() {
                bounds.origin
            } else {
                let disp_head = raw_to_display_byte(&self.text, cur.head, self.masked);
                layout
                    .position_for_index(disp_head)
                    .unwrap_or(bounds.origin)
            };
            if let Some((ref scroll, desired_epoch, ref applied_epoch)) = self.scroll_follow
                && desired_epoch != applied_epoch.get()
            {
                applied_epoch.set(desired_epoch);
                let vp = scroll.bounds();
                let vp_h: f32 = vp.size.height.into();
                if vp_h > 40.0 {
                    let margin = px(28.0);
                    let caret_top = head_pos.y;
                    let caret_bot = head_pos.y + lh;
                    let cur_off = scroll.offset();
                    let max_off = scroll.max_offset();
                    let mut next_y = cur_off.y;
                    if caret_top < vp.top() + margin {
                        next_y += (vp.top() + margin) - caret_top;
                    } else if caret_bot > vp.bottom() - margin {
                        next_y -= caret_bot - (vp.bottom() - margin);
                    }
                    let clamped_y = next_y.clamp(-max_off.height, px(0.0));
                    if (clamped_y - cur_off.y).abs() > px(0.5) {
                        scroll.set_offset(point(cur_off.x, clamped_y));
                    }
                }
            }
            if sel.start == sel.end {
                let caret_h = (lh - px(2.0)).max(px(12.0));
                let max_x = (bounds.right() - px(1.5)).max(bounds.left());
                let caret_x = head_pos.x.clamp(bounds.left(), max_x);
                let caret_bounds = Bounds::new(
                    point(caret_x, head_pos.y + px(1.0)),
                    size(px(1.5), caret_h),
                );
                window.paint_quad(fill(caret_bounds, self.caret_color));
            }
        }
    }
}

// =============================================================================
// UTF-8 Safe Boundary & Navigation Helpers
// =============================================================================

pub fn clamp_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn prev_char_boundary(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    text[..idx]
        .char_indices()
        .next_back()
        .map(|(i, _)| i)
        .unwrap_or(0)
}

fn next_char_boundary(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    text[idx..]
        .chars()
        .next()
        .map(|c| idx + c.len_utf8())
        .unwrap_or(text.len())
}

fn line_start(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    text[..idx].rfind('\n').map(|pos| pos + 1).unwrap_or(0)
}

fn line_end(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    text[idx..]
        .find('\n')
        .map(|rel| idx + rel)
        .unwrap_or(text.len())
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn prev_word_boundary(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    let mut pos = idx;
    // Skip whitespace/punctuation backwards, then skip one word backwards (macOS Option+Left).
    let mut iter = text[..idx].char_indices().rev().peekable();
    while let Some(&(i, c)) = iter.peek() {
        if !is_word_char(c) {
            pos = i;
            iter.next();
        } else {
            break;
        }
    }
    while let Some(&(i, c)) = iter.peek() {
        if is_word_char(c) {
            pos = i;
            iter.next();
        } else {
            break;
        }
    }
    pos
}

fn next_word_boundary(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    let mut pos = idx;
    // Skip whitespace/punctuation forwards, then skip one word forwards (macOS Option+Right).
    let mut iter = text[idx..].char_indices().peekable();
    while let Some(&(rel, c)) = iter.peek() {
        if !is_word_char(c) {
            pos = idx + rel + c.len_utf8();
            iter.next();
        } else {
            break;
        }
    }
    while let Some(&(rel, c)) = iter.peek() {
        if is_word_char(c) {
            pos = idx + rel + c.len_utf8();
            iter.next();
        } else {
            break;
        }
    }
    pos
}

fn prev_paragraph_start(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    let ls = line_start(text, idx);
    if idx > ls {
        ls
    } else if idx > 0 {
        line_start(text, idx - 1)
    } else {
        0
    }
}

fn next_paragraph_end(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    let le = line_end(text, idx);
    if idx < le {
        le
    } else if idx < text.len() {
        line_end(text, idx + 1)
    } else {
        text.len()
    }
}

fn move_vertical(text: &str, head: usize, delta_lines: isize, goal_col: &mut Option<usize>) -> usize {
    let head = clamp_char_boundary(text, head);
    let cur_start = line_start(text, head);
    let cur_end = line_end(text, head);
    let cur_col = text[cur_start..head].chars().count();
    let target_col = *goal_col.get_or_insert(cur_col);

    if delta_lines < 0 {
        if cur_start == 0 {
            return 0;
        }
        let prev_end = cur_start - 1;
        let prev_start = line_start(text, prev_end);
        byte_offset_for_col(&text[prev_start..prev_end], target_col) + prev_start
    } else {
        if cur_end >= text.len() {
            return text.len();
        }
        let next_start = cur_end + 1;
        let next_end = line_end(text, next_start);
        byte_offset_for_col(&text[next_start..next_end], target_col) + next_start
    }
}

fn byte_offset_for_col(line: &str, target_col: usize) -> usize {
    for (col, (byte_idx, _)) in line.char_indices().enumerate() {
        if col == target_col {
            return byte_idx;
        }
    }
    line.len()
}

fn transpose_chars(text: &mut String, cursor: &mut TextCursorState) -> bool {
    if cursor.has_selection(text) || text.is_empty() {
        return false;
    }
    let head = clamp_char_boundary(text, cursor.head);
    let at_eol = head >= text.len() || text[head..].starts_with('\n');
    let (first_start, second_start, second_end) = if at_eol {
        let s2 = prev_char_boundary(text, head);
        if s2 == 0 {
            return false;
        }
        let s1 = prev_char_boundary(text, s2);
        if s1 == s2 {
            return false;
        }
        (s1, s2, head)
    } else {
        if head == 0 {
            return false;
        }
        let s1 = prev_char_boundary(text, head);
        let e2 = next_char_boundary(text, head);
        (s1, head, e2)
    };

    let c1 = text[first_start..second_start].to_string();
    let c2 = text[second_start..second_end].to_string();
    if c1 == "\n" || c2 == "\n" {
        return false;
    }
    let swapped = format!("{}{}", c2, c1);
    text.replace_range(first_start..second_end, &swapped);
    cursor.anchor = second_end;
    cursor.head = second_end;
    cursor.goal_col = None;
    true
}

fn word_bounds_at(text: &str, index: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let idx = clamp_char_boundary(text, index.min(text.len().saturating_sub(1)));
    let mut start = idx;
    for (i, c) in text[..idx].char_indices().rev() {
        if is_word_char(c) {
            start = i;
        } else {
            break;
        }
    }
    let mut end = idx;
    for (i, c) in text[idx..].char_indices() {
        if is_word_char(c) {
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

    fn key(k: &str) -> TextKeyInput<'_> {
        TextKeyInput {
            key: k,
            key_char: None,
            cmd: false,
            ctrl: false,
            alt: false,
            shift: false,
            multiline: true,
            tab_inserts_literal: false,
            clipboard_text: None,
        }
    }

    #[test]
    fn cmd_a_copy_cut_paste_and_replace_selection_work() {
        let mut text = "Hi Elena,\nIterating now.".to_string();
        let mut cur = TextCursorState::default();
        cur.move_to_end(&text);
        let mut kill = String::new();

        // Cmd+A selects all
        let mut k = key("a");
        k.cmd = true;
        let out = apply_macos_text_key(&mut text, &mut cur, &mut kill, k);
        assert!(out.handled && !out.text_changed);
        assert_eq!(cur.selected_text(&text), "Hi Elena,\nIterating now.");

        // Cmd+C copies selected text
        let mut kc = key("c");
        kc.cmd = true;
        let out = apply_macos_text_key(&mut text, &mut cur, &mut kill, kc);
        assert_eq!(out.copy_to_clipboard.as_deref(), Some("Hi Elena,\nIterating now."));

        // Cmd+V replaces active selection
        let mut kv = key("v");
        kv.cmd = true;
        kv.clipboard_text = Some("Hello team!");
        let out = apply_macos_text_key(&mut text, &mut cur, &mut kill, kv);
        assert!(out.handled && out.text_changed);
        assert_eq!(text, "Hello team!");
        assert_eq!(cur.head, text.len());

        // Opt+Shift+Left selects "team!" then Cmd+X cuts it
        let mut ksel = key("left");
        ksel.alt = true;
        ksel.shift = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, ksel);
        assert_eq!(cur.selected_text(&text), "team!");

        let mut kx = key("x");
        kx.cmd = true;
        let out = apply_macos_text_key(&mut text, &mut cur, &mut kill, kx);
        assert!(out.text_changed);
        assert_eq!(out.copy_to_clipboard.as_deref(), Some("team!"));
        assert_eq!(text, "Hello ");
    }

    #[test]
    fn ctrl_a_e_b_f_p_n_k_u_w_y_h_d_t_o_match_macos_cocoa() {
        let mut text = "alpha beta\ngamma delta".to_string();
        let mut cur = TextCursorState::default();
        cur.move_to_end(&text);
        let mut kill = String::new();

        // Ctrl+A jumps to start of line 2 ("gamma delta")
        let mut ka = key("a");
        ka.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, ka);
        assert_eq!(cur.head, 11);

        // Ctrl+E jumps to end of line 2
        let mut ke = key("e");
        ke.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, ke);
        assert_eq!(cur.head, text.len());

        // Ctrl+P moves up to line 1 end ("alpha beta")
        let mut kp = key("p");
        kp.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kp);
        assert_eq!(cur.head, 10);

        // Ctrl+B moves back 1 char, Ctrl+T transposes 't' and 'a' -> "alpha beat"
        let mut kb = key("b");
        kb.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kb);
        let mut kt = key("t");
        kt.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kt);
        assert_eq!(text, "alpha beat\ngamma delta");

        // Ctrl+W deletes word backward ("beat") and saves to kill ring
        let mut kw = key("w");
        kw.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kw);
        assert_eq!(text, "alpha \ngamma delta");
        assert_eq!(kill, "beat");

        // Ctrl+K at end of line 1 kills the '\n' joining the lines
        let mut kk = key("k");
        kk.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kk);
        assert_eq!(text, "alpha gamma delta");
        assert_eq!(kill, "\n");

        // Ctrl+K kills to end of line ("gamma delta"), then Ctrl+Y yanks it back
        let mut kk2 = key("k");
        kk2.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kk2);
        assert_eq!(text, "alpha ");
        assert_eq!(kill, "gamma delta");

        let mut ky = key("y");
        ky.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, ky);
        assert_eq!(text, "alpha gamma delta");

        // Ctrl+O inserts newline after caret without advancing caret
        let mut ka2 = key("a");
        ka2.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, ka2);
        let mut ko = key("o");
        ko.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, ko);
        assert_eq!(text, "\nalpha gamma delta");
        assert_eq!(cur.head, 0);

        // Ctrl+D forward-deletes the '\n'
        let mut kd = key("d");
        kd.ctrl = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kd);
        assert_eq!(text, "alpha gamma delta");
    }

    #[test]
    fn cmd_arrows_opt_arrows_delete_and_unicode_are_safe() {
        let mut text = "café — superapp v2\nsecond line".to_string();
        let mut cur = TextCursorState::default();
        cur.move_to_end(&text);
        let mut kill = String::new();

        // Cmd+Up jumps to 0
        let mut kup = key("up");
        kup.cmd = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kup);
        assert_eq!(cur.head, 0);

        // Opt+Right jumps past "café"
        let mut kopt = key("right");
        kopt.alt = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kopt);
        assert_eq!(&text[..cur.head], "café");

        // Opt+Delete removes " — superapp"
        let mut kdel = key("delete");
        kdel.alt = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kdel);
        assert_eq!(text, "café v2\nsecond line");

        // Cmd+Right jumps to end of line 1, Cmd+Backspace kills whole line 1
        let mut kr = key("right");
        kr.cmd = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kr);
        let mut kbs = key("backspace");
        kbs.cmd = true;
        apply_macos_text_key(&mut text, &mut cur, &mut kill, kbs);
        assert_eq!(text, "\nsecond line");
        assert_eq!(kill, "café v2");

        // Single-line paste strips newlines cleanly
        let mut single = "abc".to_string();
        let mut scur = TextCursorState::default();
        scur.move_to_end(&single);
        let mut kv = key("v");
        kv.cmd = true;
        kv.multiline = false;
        kv.clipboard_text = Some("one\ntwo\r\nthree");
        apply_macos_text_key(&mut single, &mut scur, &mut kill, kv);
        assert_eq!(single, "abcone two three");

        // Cmd+A followed by Ctrl+A jumps to start of line 1 (0), and Shift+Cmd+A is left to shell
        let mut multi = "first\nsecond".to_string();
        let mut mcur = TextCursorState::default();
        let mut ka = key("a");
        ka.cmd = true;
        apply_macos_text_key(&mut multi, &mut mcur, &mut kill, ka);
        assert_eq!(mcur.selected_text(&multi), "first\nsecond");

        let mut kca = key("a");
        kca.ctrl = true;
        apply_macos_text_key(&mut multi, &mut mcur, &mut kill, kca);
        assert_eq!(mcur.head, 0);
        assert!(!mcur.has_selection(&multi));

        let mut ksa = key("a");
        ksa.cmd = true;
        ksa.shift = true;
        let out = apply_macos_text_key(&mut multi, &mut mcur, &mut kill, ksa);
        assert!(!out.handled);
    }

    #[test]
    fn masked_editable_text_maps_raw_and_bullet_byte_offsets_losslessly() {
        let raw = "GOCSPX-café-42";
        for (byte_idx, _) in raw.char_indices() {
            let disp = raw_to_display_byte(raw, byte_idx, true);
            assert_eq!(display_to_raw_byte(raw, disp, true), byte_idx);
        }
        let disp_end = raw_to_display_byte(raw, raw.len(), true);
        assert_eq!(disp_end, raw.chars().count() * MASK_BULLET.len());
        assert_eq!(display_to_raw_byte(raw, disp_end, true), raw.len());
    }

    #[test]
    fn four_column_tab_stops_and_literal_tab_input_roundtrip_cleanly() {
        let raw = "\tab\tc\n12\td";
        assert_eq!(expand_tabs_for_display(raw), "    ab  c\n12  d");
        assert_eq!(raw_to_display_byte(raw, 0, false), 0);
        assert_eq!(raw_to_display_byte(raw, 1, false), 4);
        assert_eq!(raw_to_display_byte(raw, 3, false), 6);
        assert_eq!(raw_to_display_byte(raw, 4, false), 8);
        assert_eq!(display_to_raw_byte(raw, 0, false), 0);
        assert_eq!(display_to_raw_byte(raw, 4, false), 1);
        assert_eq!(display_to_raw_byte(raw, 8, false), 4);

        let mut text = "a".to_string();
        let mut cur = TextCursorState::default();
        cur.move_to_end(&text);
        let mut kill = String::new();
        let mut kt = key("tab");
        kt.tab_inserts_literal = true;
        let out = apply_macos_text_key(&mut text, &mut cur, &mut kill, kt);
        assert!(out.handled && out.text_changed);
        assert_eq!(text, "a\t");
    }

    #[test]
    fn merged_markdown_and_selection_highlights_never_overlap() {
        let raw = "**bold** plain";
        let spans = superapp_core::markdown_source_spans(raw);
        let dim = gpui::hsla(0.0, 0.0, 0.4, 1.0);
        let bg = gpui::hsla(0.0, 0.0, 0.85, 1.0);
        let runs = merge_style_and_selection_highlights(raw, raw.len(), false, &spans, Some(4..12), dim, bg);
        assert!(runs.windows(2).all(|w| w[0].0.end <= w[1].0.start));
        // Inside **bold** & selection -> BOTH bold and selection bg present!
        assert!(runs.iter().any(|(r, hl)| r.start == 4 && r.end == 8 && hl.font_weight == Some(FontWeight::BOLD) && hl.background_color == Some(bg)));
    }

    #[test]
    fn tabbed_style_span_projection_matches_exact_mapping_and_stays_linear() {
        let mut raw = String::new();
        for i in 0..500 {
            raw.push_str(&format!("- **item {i}**\t*em {i}*\t`code`\n"));
        }
        let disp = expand_tabs_for_display(&raw);
        let spans = superapp_core::markdown_source_spans(&raw);
        assert!(spans.len() >= 1_500, "got {} spans", spans.len());
        let projected = project_style_spans_to_display(&raw, disp.len(), &spans);
        assert_eq!(projected.len(), spans.len());
        // Spot-check exact match with reference scalar mapper at start, middle, and end.
        for idx in [0, spans.len() / 2, spans.len() - 1] {
            let s = &spans[idx];
            let exp_start = raw_to_display_byte(&raw, s.start, false);
            let exp_end = raw_to_display_byte(&raw, s.end, false);
            assert_eq!(projected[idx].0, exp_start..exp_end);
        }
    }
}
