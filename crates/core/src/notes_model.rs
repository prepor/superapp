//! Pure domain model, CommonMark source span parser, revision hashing,
//! title/excerpt derivation, and burst-coalesced document undo stack for Superapp v2 Notes.
//!
//! Zero I/O, zero OS/UI dependencies — shared identically by `superapp-core`, `superapp-notes`,
//! macOS GPUI desktop, Android Fold 8 JNI/Compose, and headless tests.

use std::collections::{HashMap, VecDeque};

use pulldown_cmark::{Event, Options, Parser, Tag};
use sha2::{Digest, Sha256};

use crate::listview::sanitize_single_line;

/// Maximum UTF-8 byte length of a single note body (256 KiB, ~40,000 words).
/// Fits comfortably inside `SyncOp`'s 384 KiB uncompressed / 256 KiB compressed cap.
pub const MAX_NOTE_BYTES: usize = 256 * 1024;

/// Soft warning threshold shown subtly in the editor footer as a note approaches `MAX_NOTE_BYTES`.
pub const NOTE_SIZE_WARN_BYTES: usize = 220 * 1024;

/// Maximum Unicode scalar values retained in a derived note title.
pub const MAX_NOTE_TITLE_CHARS: usize = 100;

/// Maximum Unicode scalar values retained in a derived 1-line list excerpt.
pub const MAX_NOTE_EXCERPT_CHARS: usize = 140;

/// Maximum UTF-8 bytes returned per `notes.read` page (64 KiB, matching v1 & `sql.query` cap).
pub const NOTE_READ_PAGE_BYTES: usize = 64 * 1024;

/// Maximum note body byte size parsed synchronously on the UI/core hot path (< 0.2ms).
/// Larger notes (32–256 KiB) compute spans off-thread with safe stale-span clamping.
pub const SYNC_SPAN_PARSE_MAX_BYTES: usize = 32 * 1024;

/// Duration of the Bottom Action Bar Trash Undo alert in milliseconds (10 seconds).
pub const NOTES_TRASH_UNDO_ALERT_MS: u64 = 10_000;

/// Maximum undo checkpoints retained per open document editor.
pub const DOCUMENT_UNDO_MAX_STEPS: usize = 200;

/// Maximum aggregate text memory retained in a single editor's undo history (8 MiB).
pub const DOCUMENT_UNDO_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Idle gap in milliseconds after which a new typing burst starts a fresh undo checkpoint.
pub const DOCUMENT_UNDO_COALESCE_MS: u64 = 750;

/// Active vs Trash scope for `notes.list`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum NotesScope {
    #[default]
    Active,
    Trash,
}

impl NotesScope {
    pub fn from_arg(arg: &str) -> Self {
        if arg.trim().eq_ignore_ascii_case("trash") {
            Self::Trash
        } else {
            Self::Active
        }
    }

    pub fn arg(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Trash => "trash",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Active => "Notes",
            Self::Trash => "Notes · Trash",
        }
    }
}

/// Presentation mode inside `notes.editor`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum NoteViewMode {
    /// Editable CodeMirror-style plain Markdown source with visible syntax & style spans.
    #[default]
    Source,
    /// Rendered monochrome `RichDocument` view for clean reading & clickable links.
    Read,
}

/// Inline autosave indicator shown quietly at the bottom of `notes.editor`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum NoteSaveStatus {
    #[default]
    Saved,
    Saving,
    Error(String),
}

/// Visual presentation of `Brick::Editor`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EditorPresentation {
    /// Framed inset card with uppercase header label (used by Mail Draft compose).
    #[default]
    Card,
    /// Full-panel distraction-free writing surface (used by Notes and future Files).
    Document,
}

/// Optional syntax styling mode for `Brick::Editor`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EditorSyntax {
    #[default]
    Plain,
    MarkdownSource,
}

/// Monochrome typographic style applied to a source range (zero line-height/metric shifts).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SourceStyle {
    #[cfg_attr(feature = "serde", serde(default))]
    pub bold: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub italic: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub dim: bool,
}

impl SourceStyle {
    pub fn is_plain(self) -> bool {
        !self.bold && !self.italic && !self.dim
    }
}

/// Half-open styled span `[start, end)` within editor source text.
/// In Rust core / GPUI offsets are UTF-8 byte indices; Android JNI projects them to UTF-16 units.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SourceStyleSpan {
    pub start: usize,
    pub end: usize,
    pub style: SourceStyle,
}

/// Compact metadata row hydrated for `notes.list` and `⌘K` Launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NoteSummary {
    pub id: String,
    pub title: String,
    pub excerpt: String,
    pub revision: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub trashed_ms: Option<i64>,
    pub time_label: String,
    pub body_bytes: usize,
}

/// Complete note record hydrated for open/previewed `notes.editor` panels.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NoteRecord {
    pub id: String,
    pub title: String,
    pub body: String,
    pub excerpt: String,
    pub revision: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub trashed_ms: Option<i64>,
    pub deleted_ms: Option<i64>,
    pub time_label: String,
}

impl NoteRecord {
    pub fn summary(&self) -> NoteSummary {
        NoteSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            excerpt: self.excerpt.clone(),
            revision: self.revision.clone(),
            created_ms: self.created_ms,
            updated_ms: self.updated_ms,
            trashed_ms: self.trashed_ms,
            time_label: self.time_label.clone(),
            body_bytes: self.body.len(),
        }
    }

    pub fn is_trashed(&self) -> bool {
        self.trashed_ms.is_some() && self.deleted_ms.is_none()
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted_ms.is_some()
    }
}

/// Full Notes hydration payload pushed from `NotesEngine` to `ShellState`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NotesHydration {
    pub active_notes: Vec<NoteSummary>,
    pub trashed_notes: Vec<NoteSummary>,
    pub loaded_notes: HashMap<String, NoteRecord>,
}

// =============================================================================
// Text Normalization, Derived Title/Excerpt, Validation & Revision Hashing
// =============================================================================

/// Normalizes CRLF and lone CR line endings to LF (`\n`).
pub fn normalize_note_body(raw: &str) -> String {
    if !raw.contains('\r') {
        return raw.to_string();
    }
    raw.replace("\r\n", "\n").replace('\r', "\n")
}

/// Maximum JSON-escaped body byte ceiling so every accepted note fits strictly inside
/// `SyncOp`'s 384 KiB uncompressed envelope (even pathological strings full of `\` / `"` / control chars).
pub const MAX_NOTE_JSON_ESCAPED_BYTES: usize = 360_000;

/// Computes the exact JSON string-escaped byte length of `s` (without surrounding quotes).
pub fn json_escaped_body_len(s: &str) -> usize {
    let mut len = 0usize;
    for b in s.bytes() {
        len += match b {
            b'"' | b'\\' | 0x08 | 0x0C | b'\n' | b'\r' | b'\t' => 2,
            0x00..=0x1F => 6, // `\u00XX`
            _ => 1,
        };
    }
    len
}

/// Validates that `body` fits within `MAX_NOTE_BYTES` (256 KiB UTF-8) AND its JSON-escaped
/// representation fits safely inside `SyncOp`'s 384 KiB uncompressed envelope.
pub fn validate_note_body(body: &str) -> Result<(), String> {
    if body.len() > MAX_NOTE_BYTES {
        let actual_kib = body.len().div_ceil(1024);
        let max_kib = MAX_NOTE_BYTES / 1024;
        return Err(format!(
            "Note exceeds maximum size ({actual_kib} KiB > {max_kib} KiB limit)"
        ));
    }
    let escaped = json_escaped_body_len(body);
    if escaped > MAX_NOTE_JSON_ESCAPED_BYTES {
        let actual_kib = escaped.div_ceil(1024);
        let max_kib = MAX_NOTE_JSON_ESCAPED_BYTES / 1024;
        return Err(format!(
            "Note exceeds sync serialization limit ({actual_kib} KiB escaped > {max_kib} KiB limit)"
        ));
    }
    Ok(())
}

/// Converts a UTF-16 code-unit offset into a valid UTF-8 byte offset inside `text` (clamped).
pub fn utf16_offset_to_utf8(text: &str, utf16_off: usize) -> usize {
    let mut u16_acc = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if u16_acc >= utf16_off {
            return byte_idx;
        }
        u16_acc += ch.len_utf16();
    }
    text.len()
}

/// Converts a UTF-8 byte offset inside `text` into a UTF-16 code-unit offset (clamped).
pub fn utf8_offset_to_utf16(text: &str, byte_off: usize) -> usize {
    let clamped = clamp_char_boundary(text, byte_off);
    text[..clamped].encode_utf16().count()
}

/// Derives a single-line title from the first non-empty line of a Markdown note.
/// Strips leading `#` heading markers, sanitizes control characters, caps at 100 chars,
/// and falls back to `"Untitled"`.
pub fn derive_note_title(body: &str) -> String {
    let line = body
        .lines()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let stripped = line.trim_start_matches('#').trim();
    let clean = sanitize_single_line(stripped);
    if clean.is_empty() {
        "Untitled".into()
    } else {
        clean.chars().take(MAX_NOTE_TITLE_CHARS).collect()
    }
}

/// Derives a clean single-line excerpt from the first non-empty line AFTER the title line.
pub fn derive_note_excerpt(body: &str) -> String {
    let mut lines = body.lines().map(str::trim).filter(|s| !s.is_empty());
    let _title_line = lines.next();
    let Some(second) = lines.next() else {
        return String::new();
    };
    let mut s = second.trim_start_matches('#').trim_start();
    if let Some(rest) = s.strip_prefix('>') {
        s = rest.trim_start();
    }
    if let Some(rest) = s
        .strip_prefix("- [ ] ")
        .or_else(|| s.strip_prefix("- [x] "))
        .or_else(|| s.strip_prefix("- [X] "))
        .or_else(|| s.strip_prefix("- "))
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("+ "))
    {
        s = rest.trim_start();
    }
    let clean = sanitize_single_line(s);
    clean.chars().take(MAX_NOTE_EXCERPT_CHARS).collect()
}

/// Deterministic 128-bit revision token (32 lowercase hex chars of `SHA-256(id || '\0' || body)`).
/// Scoped to `id` so a revision token from another note can never authorize an edit.
pub fn compute_note_revision(id: &str, body: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(id.as_bytes());
    hasher.update([0u8]);
    hasher.update(body.as_bytes());
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &b in &digest[..16] {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Formats a compact human-readable relative/calendar timestamp from Unix ms.
pub fn format_note_time_label(ts_ms: i64, now_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::new();
    }
    let diff_ms = now_ms.saturating_sub(ts_ms);
    if diff_ms < 60_000 {
        return "Just now".into();
    }
    let mins = diff_ms / 60_000;
    if mins < 60 {
        return format!("{mins}m");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours}h");
    }
    let days = hours / 24;
    if days == 1 {
        return "Yesterday".into();
    }
    if days < 7 {
        return format!("{days}d");
    }
    // Pure calendar conversion (Howard Hinnant's civil_from_days) so superapp-core stays chrono-free.
    let total_days = ts_ms.div_euclid(86_400_000);
    let (year, month, day) = civil_from_days(total_days);
    let (now_year, _, _) = civil_from_days(now_ms.div_euclid(86_400_000));
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon = MONTHS.get((month.saturating_sub(1)) as usize).copied().unwrap_or("Jan");
    if year == now_year {
        format!("{mon} {day}")
    } else {
        format!("{mon} {day}, {year}")
    }
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

// =============================================================================
// CommonMark Source Span Parser (CodeMirror Markdown Source Mode)
// =============================================================================

/// Parses plain Markdown source with CommonMark + GFM strikethrough offsets into
/// sorted, non-overlapping [`SourceStyleSpan`]s (UTF-8 byte offsets).
///
/// Mirrors CodeMirror's Markdown source mode & Superapp v1:
/// - Delimiters remain visible (`**bold**`, `*italic*`, `# Heading`)
/// - Headings & strong spans -> `bold` (normal editor font size)
/// - Emphasis -> `italic`
/// - Inline/fenced code, blockquotes, links, strikethrough -> `dim`
/// - Zero language syntax coloring inside fenced code blocks
pub fn markdown_source_spans(text: &str) -> Vec<SourceStyleSpan> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut changes: Vec<(usize, i32, SourceStyle)> = Vec::new();
    for (event, range) in Parser::new_ext(text, Options::ENABLE_STRIKETHROUGH).into_offset_iter() {
        let style = match event {
            Event::Start(Tag::Strong | Tag::Heading { .. }) => SourceStyle {
                bold: true,
                ..SourceStyle::default()
            },
            Event::Start(Tag::Emphasis) => SourceStyle {
                italic: true,
                ..SourceStyle::default()
            },
            Event::Start(
                Tag::CodeBlock(_) | Tag::BlockQuote(_) | Tag::Strikethrough | Tag::Link { .. },
            )
            | Event::Code(_) => SourceStyle {
                dim: true,
                ..SourceStyle::default()
            },
            _ => continue,
        };
        if range.start < range.end && range.end <= text.len() {
            changes.push((range.start, 1, style));
            changes.push((range.end, -1, style));
        }
    }
    if changes.is_empty() {
        return Vec::new();
    }
    changes.sort_by_key(|c| c.0);

    let mut counts = [0i32; 3];
    let mut prev = 0usize;
    let mut spans: Vec<SourceStyleSpan> = Vec::new();

    for (offset, delta, style) in changes {
        let active = SourceStyle {
            bold: counts[0] > 0,
            italic: counts[1] > 0,
            dim: counts[2] > 0,
        };
        if prev < offset
            && !active.is_plain()
            && text.is_char_boundary(prev)
            && text.is_char_boundary(offset)
        {
            if let Some(last) = spans.last_mut()
                && last.end == prev
                && last.style == active
            {
                last.end = offset;
            } else {
                spans.push(SourceStyleSpan {
                    start: prev,
                    end: offset,
                    style: active,
                });
            }
        }
        if style.bold {
            counts[0] += delta;
        }
        if style.italic {
            counts[1] += delta;
        }
        if style.dim {
            counts[2] += delta;
        }
        prev = offset;
    }

    spans
}

/// Projects sorted non-overlapping UTF-8 byte [`SourceStyleSpan`]s into UTF-16 code-unit
/// spans for Android Jetpack Compose `AnnotatedString` in a single O(n) pass.
pub fn utf8_spans_to_utf16(text: &str, spans: &[SourceStyleSpan]) -> Vec<SourceStyleSpan> {
    if spans.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(spans.len());
    let mut byte_pos = 0usize;
    let mut utf16_pos = 0usize;

    let advance_to = |target: usize, byte_pos: &mut usize, utf16_pos: &mut usize| -> usize {
        let clamped = clamp_char_boundary(text, target);
        if clamped > *byte_pos {
            for ch in text[*byte_pos..clamped].chars() {
                *utf16_pos += ch.len_utf16();
            }
            *byte_pos = clamped;
        }
        *utf16_pos
    };

    for span in spans {
        let start_b = span.start.min(text.len());
        let end_b = span.end.min(text.len());
        if start_b >= end_b || start_b < byte_pos {
            continue;
        }
        let s16 = advance_to(start_b, &mut byte_pos, &mut utf16_pos);
        let e16 = advance_to(end_b, &mut byte_pos, &mut utf16_pos);
        if s16 < e16 {
            out.push(SourceStyleSpan {
                start: s16,
                end: e16,
                style: span.style,
            });
        }
    }
    out
}

/// Clamps an arbitrary byte offset downward to a valid UTF-8 char boundary in `text`.
pub fn clamp_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Safely clamps cached spans to a newer text buffer while an async re-parse is in flight.
pub fn clamp_style_spans(text: &str, spans: &[SourceStyleSpan]) -> Vec<SourceStyleSpan> {
    let mut out = Vec::new();
    for s in spans {
        if s.start >= text.len() {
            break;
        }
        let start = clamp_char_boundary(text, s.start);
        let end = clamp_char_boundary(text, s.end.min(text.len()));
        if start < end {
            out.push(SourceStyleSpan {
                start,
                end,
                style: s.style,
            });
        }
    }
    out
}

// =============================================================================
// Burst-Coalesced Document Undo / Redo Stack (with Caret Restore)
// =============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoSnapshot {
    pub text: String,
    pub anchor: usize,
    pub head: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BurstKind {
    None,
    InsertWord,
    InsertSpace,
    Delete,
    External,
}

/// Burst- and word-boundary-coalesced document undo/redo stack retaining up to
/// [`DOCUMENT_UNDO_MAX_STEPS`] checkpoints within an [`DOCUMENT_UNDO_MAX_BYTES`] budget.
#[derive(Clone, Debug)]
pub struct DocumentUndoStack {
    past: VecDeque<UndoSnapshot>,
    present: UndoSnapshot,
    future: Vec<UndoSnapshot>,
    past_bytes: usize,
    last_edit_ms: u64,
    last_kind: BurstKind,
    max_steps: usize,
    max_bytes: usize,
}

impl DocumentUndoStack {
    pub fn new(initial: String) -> Self {
        let len = initial.len();
        Self {
            past: VecDeque::new(),
            present: UndoSnapshot {
                text: initial,
                anchor: len,
                head: len,
            },
            future: Vec::new(),
            past_bytes: 0,
            last_edit_ms: 0,
            last_kind: BurstKind::None,
            max_steps: DOCUMENT_UNDO_MAX_STEPS,
            max_bytes: DOCUMENT_UNDO_MAX_BYTES,
        }
    }

    pub fn current_text(&self) -> &str {
        &self.present.text
    }

    pub fn current_snapshot(&self) -> &UndoSnapshot {
        &self.present
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    pub fn undo_depth(&self) -> usize {
        self.past.len()
    }

    pub fn reset(&mut self, text: String) {
        let len = text.len();
        self.past.clear();
        self.future.clear();
        self.past_bytes = 0;
        self.present = UndoSnapshot {
            text,
            anchor: len,
            head: len,
        };
        self.last_edit_ms = 0;
        self.last_kind = BurstKind::None;
    }

    /// Commits a user edit at `now_ms`, coalescing rapid contiguous typing or backspace runs
    /// while breaking cleanly on idle gaps, caret jumps, word/newline transitions, paste/cut, or `force_break`.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_edit_with_before_cursor(
        &mut self,
        next: String,
        before_anchor: Option<usize>,
        before_head: Option<usize>,
        anchor: usize,
        head: usize,
        now_ms: u64,
        force_break: bool,
    ) -> bool {
        let next_anchor = clamp_char_boundary(&next, anchor);
        let next_head = clamp_char_boundary(&next, head);
        if next == self.present.text {
            self.present.anchor = next_anchor;
            self.present.head = next_head;
            return false;
        }

        let caret_jumped = match (before_anchor, before_head) {
            (Some(ba), Some(bh)) => {
                let cba = clamp_char_boundary(&self.present.text, ba);
                let cbh = clamp_char_boundary(&self.present.text, bh);
                let jumped = cbh != self.present.head || cba != cbh;
                // Record exact pre-edit caret/selection on the snapshot about to become the undo target.
                if jumped || self.past.is_empty() || force_break {
                    self.present.anchor = cba;
                    self.present.head = cbh;
                }
                jumped
            }
            _ => false,
        };

        let edit_kind = classify_edit(&self.present.text, &next);
        let elapsed = now_ms.saturating_sub(self.last_edit_ms);
        let within_window = self.last_edit_ms > 0 && elapsed <= DOCUMENT_UNDO_COALESCE_MS;

        // Only coalesce when we already have a pre-burst checkpoint in `past`, no forced break,
        // caret stayed contiguous, within the idle window, and compatible edit kind.
        let can_coalesce = !force_break
            && !caret_jumped
            && !self.past.is_empty()
            && within_window
            && matches!(
                (self.last_kind, edit_kind),
                (BurstKind::InsertWord, BurstKind::InsertWord)
                    | (BurstKind::InsertWord, BurstKind::InsertSpace)
                    | (BurstKind::InsertSpace, BurstKind::InsertSpace)
                    | (BurstKind::Delete, BurstKind::Delete)
            );

        let next_snap = UndoSnapshot {
            text: next,
            anchor: next_anchor,
            head: next_head,
        };

        if can_coalesce {
            self.present = next_snap;
            self.future.clear();
            self.last_edit_ms = now_ms;
            self.last_kind = edit_kind;
        } else {
            self.push_checkpoint(next_snap, now_ms, edit_kind);
        }
        true
    }

    /// Commits a user edit without explicit pre-edit caret metadata (convenience wrapper).
    pub fn commit_edit(
        &mut self,
        next: String,
        anchor: usize,
        head: usize,
        now_ms: u64,
        force_break: bool,
    ) -> bool {
        self.commit_edit_with_before_cursor(next, None, None, anchor, head, now_ms, force_break)
    }

    /// Commits an external update (Agent `notes.update` or remote Sync apply) as a distinct
    /// undoable step so the user can always `Cmd+Z` back to what was in the editor before it.
    pub fn commit_external(&mut self, next: String) -> bool {
        if next == self.present.text {
            return false;
        }
        let anchor = clamp_char_boundary(&next, self.present.anchor);
        let head = clamp_char_boundary(&next, self.present.head);
        let next_snap = UndoSnapshot {
            text: next,
            anchor,
            head,
        };
        self.push_checkpoint(next_snap, 0, BurstKind::External);
        true
    }

    fn push_checkpoint(&mut self, next_snap: UndoSnapshot, now_ms: u64, kind: BurstKind) {
        let prev = std::mem::replace(&mut self.present, next_snap);
        self.past_bytes = self.past_bytes.saturating_add(prev.text.len());
        self.past.push_back(prev);
        while self.past.len() > self.max_steps
            || (self.past.len() > 1 && self.past_bytes > self.max_bytes)
        {
            if let Some(evicted) = self.past.pop_front() {
                self.past_bytes = self.past_bytes.saturating_sub(evicted.text.len());
            } else {
                break;
            }
        }
        self.future.clear();
        self.last_edit_ms = now_ms;
        self.last_kind = kind;
    }

    pub fn undo(&mut self) -> Option<&UndoSnapshot> {
        let prev = self.past.pop_back()?;
        self.past_bytes = self.past_bytes.saturating_sub(prev.text.len());
        let cur = std::mem::replace(&mut self.present, prev);
        self.future.push(cur);
        self.last_kind = BurstKind::None;
        Some(&self.present)
    }

    pub fn redo(&mut self) -> Option<&UndoSnapshot> {
        let next = self.future.pop()?;
        let cur = std::mem::replace(&mut self.present, next);
        self.past_bytes = self.past_bytes.saturating_add(cur.text.len());
        self.past.push_back(cur);
        self.last_kind = BurstKind::None;
        Some(&self.present)
    }
}

fn classify_edit(old: &str, new: &str) -> BurstKind {
    // Fast common prefix / suffix scan to classify single-char typing vs bulk paste/replace.
    let old_b = old.as_bytes();
    let new_b = new.as_bytes();
    let mut prefix = 0usize;
    let min_len = old_b.len().min(new_b.len());
    while prefix < min_len && old_b[prefix] == new_b[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!old.is_char_boundary(prefix) || !new.is_char_boundary(prefix)) {
        prefix -= 1;
    }
    let mut suffix = 0usize;
    let max_suffix = min_len.saturating_sub(prefix);
    while suffix < max_suffix
        && old_b[old_b.len() - 1 - suffix] == new_b[new_b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    while suffix > 0
        && (!old.is_char_boundary(old_b.len() - suffix)
            || !new.is_char_boundary(new_b.len() - suffix))
    {
        suffix -= 1;
    }

    let removed = &old[prefix..old_b.len() - suffix];
    let inserted = &new[prefix..new_b.len() - suffix];

    if removed.is_empty() && !inserted.is_empty() {
        // Pure insertion: coalesce single-char typing (no newline); break on newline or paste.
        let mut chars = inserted.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            if ch == '\n' {
                return BurstKind::None;
            }
            if ch.is_whitespace() {
                return BurstKind::InsertSpace;
            }
            return BurstKind::InsertWord;
        }
        return BurstKind::None;
    }

    if inserted.is_empty() && !removed.is_empty() {
        let mut chars = removed.chars();
        if let (Some(ch), None) = (chars.next(), chars.next())
            && ch != '\n'
        {
            return BurstKind::Delete;
        }
        return BurstKind::None;
    }

    BurstKind::None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style_at(text: &str, needle: &str) -> SourceStyle {
        let idx = text.find(needle).expect("needle present");
        markdown_source_spans(text)
            .into_iter()
            .find(|s| idx >= s.start && idx < s.end)
            .map(|s| s.style)
            .unwrap_or_default()
    }

    #[test]
    fn title_and_excerpt_derivation_follow_v1_rules() {
        assert_eq!(derive_note_title(""), "Untitled");
        assert_eq!(derive_note_title("   \n\t\n#   "), "Untitled");
        assert_eq!(derive_note_title("\n\n## Project Plan\n\nBody line"), "Project Plan");
        assert_eq!(derive_note_excerpt("\n\n## Project Plan\n\n- [ ] Ship M1"), "Ship M1");
        assert_eq!(derive_note_excerpt("# Single line only"), "");
        let long = format!("# {}", "a".repeat(150));
        assert_eq!(derive_note_title(&long).chars().count(), MAX_NOTE_TITLE_CHARS);
    }

    #[test]
    fn commonmark_source_spans_handle_nesting_escapes_code_and_unicode() {
        let text = "# Heading\n\n**bold *nested*** café _italic_\n\n\\*literal\\* snake_case_name\n\n`**code**` ~~gone~~\n\n> quoted\n\n```rust\n**fenced**\n```\n";
        assert!(style_at(text, "Heading").bold);
        assert!(style_at(text, "bold").bold);
        let nested = style_at(text, "nested");
        assert!(nested.bold && nested.italic);
        assert!(style_at(text, "italic").italic);
        assert!(style_at(text, "code").dim && !style_at(text, "code").bold);
        assert!(style_at(text, "gone").dim);
        assert!(style_at(text, "quoted").dim);
        assert!(style_at(text, "fenced").dim && !style_at(text, "fenced").bold);
        for plain in ["literal", "snake"] {
            assert_eq!(style_at(text, plain), SourceStyle::default(), "{plain}");
        }
        let spans = markdown_source_spans(text);
        for s in &spans {
            assert!(text.is_char_boundary(s.start) && text.is_char_boundary(s.end));
            assert!(s.start < s.end);
        }
        assert!(spans.windows(2).all(|w| w[0].end <= w[1].start));
    }

    #[test]
    fn utf8_to_utf16_projection_handles_surrogate_pairs_and_accented_chars() {
        let text = "🚀 **café** _ok_";
        let utf8_spans = markdown_source_spans(text);
        let utf16_spans = utf8_spans_to_utf16(text, &utf8_spans);
        assert_eq!(utf8_spans.len(), utf16_spans.len());
        let units: Vec<u16> = text.encode_utf16().collect();
        for s in &utf16_spans {
            assert!(s.start < s.end && s.end <= units.len());
            let decoded = String::from_utf16(&units[s.start..s.end]).expect("valid utf16 slice");
            assert!(decoded.contains("café") || decoded.contains("ok"));
        }
    }

    #[test]
    fn document_undo_stack_coalesces_typing_bursts_and_restores_caret() {
        let mut stack = DocumentUndoStack::new(String::new());
        // Type "hello" rapidly -> coalesces into one undo step back to ""
        stack.commit_edit("h".into(), 1, 1, 100, false);
        stack.commit_edit("he".into(), 2, 2, 150, false);
        stack.commit_edit("hel".into(), 3, 3, 200, false);
        stack.commit_edit("hell".into(), 4, 4, 250, false);
        stack.commit_edit("hello".into(), 5, 5, 300, false);
        stack.commit_edit("hello ".into(), 6, 6, 350, false);
        assert_eq!(stack.undo_depth(), 1);

        // Next word after space breaks cleanly into a second undo step
        stack.commit_edit("hello w".into(), 7, 7, 400, false);
        stack.commit_edit("hello wo".into(), 8, 8, 450, false);
        assert_eq!(stack.undo_depth(), 2);

        // External agent update is its own undoable checkpoint
        assert!(stack.commit_external("hello world!".into()));
        assert_eq!(stack.undo_depth(), 3);

        let u1 = stack.undo().unwrap().clone();
        assert_eq!(u1.text, "hello wo");
        assert_eq!(u1.head, 8);

        let u2 = stack.undo().unwrap().clone();
        assert_eq!(u2.text, "hello ");
        assert_eq!(u2.head, 6);

        let u3 = stack.undo().unwrap().clone();
        assert_eq!(u3.text, "");
        assert_eq!(u3.head, 0);

        let r1 = stack.redo().unwrap().clone();
        assert_eq!(r1.text, "hello ");
    }

    #[test]
    fn note_revision_is_scoped_to_id_and_body() {
        let r1 = compute_note_revision("note-1", "hello");
        let r2 = compute_note_revision("note-2", "hello");
        let r3 = compute_note_revision("note-1", "hello!");
        assert_eq!(r1.len(), 32);
        assert_ne!(r1, r2);
        assert_ne!(r1, r3);
        assert_eq!(r1, compute_note_revision("note-1", "hello"));
    }

    #[test]
    fn validate_note_body_enforces_256_kib_and_json_escaped_limits() {
        assert!(validate_note_body(&"a".repeat(MAX_NOTE_BYTES)).is_ok());
        assert!(validate_note_body(&"a".repeat(MAX_NOTE_BYTES + 1)).is_err());
        // 200,000 backslashes are < 256 KiB raw, but JSON-escape to 400,000 bytes (> SyncOp ceiling)
        let backslashes = "\\".repeat(200_000);
        assert!(backslashes.len() <= MAX_NOTE_BYTES);
        assert!(validate_note_body(&backslashes).is_err());
    }

    #[test]
    fn caret_jump_breaks_undo_burst_and_restores_exact_pre_edit_cursor() {
        let mut stack = DocumentUndoStack::new(String::new());
        stack.commit_edit_with_before_cursor("a".into(), Some(0), Some(0), 1, 1, 100, false);
        stack.commit_edit_with_before_cursor("ab".into(), Some(1), Some(1), 2, 2, 150, false);
        stack.commit_edit_with_before_cursor("abc".into(), Some(2), Some(2), 3, 3, 200, false);
        assert_eq!(stack.undo_depth(), 1);

        // User moves caret back to offset 0 and types 'X' within 50ms -> MUST start a new burst
        // and save pre-edit caret (0, 0) on the checkpoint!
        stack.commit_edit_with_before_cursor("Xabc".into(), Some(0), Some(0), 1, 1, 250, false);
        assert_eq!(stack.undo_depth(), 2);

        let undone = stack.undo().unwrap().clone();
        assert_eq!(undone.text, "abc");
        assert_eq!((undone.anchor, undone.head), (0, 0));
    }
}
