//! Hyperlink resolution for `Cmd+Click` and `Cmd+Hover` underline highlights:
//! 1. Native OSC 8 hyperlinks via Ghostty's `GridRef::hyperlink_uri` (cached directly on
//!    `TerminalFrame` for lock-free UI hit-testing with zero worker round-trips).
//! 2. Soft-wrap-aware plain-text URL detection (`https://`, `http://`, `mailto:`), including
//!    lines whose opening scheme scrolled just above viewport row 0.
//!
//! Strictly allows only `https://`, `http://`, and `mailto:` schemes so untrusted
//! terminal output can never trigger `file://`, `javascript:`, or custom OS handlers.

use libghostty_vt::Terminal;
use libghostty_vt::error::Error as VtError;
use libghostty_vt::screen::CellWide;
use libghostty_vt::terminal::{Point, PointCoordinate};

use crate::engine::TerminalFrame;

pub(crate) const MAX_HYPERLINK_BYTES: usize = 8192;
const MAX_WRAP_SCAN_ROWS: u16 = 16;

/// One contiguous range of cells on a single viewport row belonging to a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkSpan {
    pub row: u16,
    pub start_col: u16,
    /// Inclusive end column (includes trailing wide-character spacer when applicable).
    pub end_col: u16,
}

/// A resolved clickable hyperlink under a viewport cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoveredLink {
    pub url: String,
    pub spans: Vec<LinkSpan>,
    pub is_osc8: bool,
}

/// Strict URL allowlist matching Superapp desktop's external URL policy.
pub fn is_allowed_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_HYPERLINK_BYTES {
        return false;
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("https://") {
        return has_url_host(rest);
    }
    if let Some(rest) = lower.strip_prefix("http://") {
        return has_url_host(rest);
    }
    if let Some(rest) = lower.strip_prefix("mailto:") {
        return !rest.is_empty() && rest.contains('@') && !rest.starts_with('@');
    }
    false
}

fn has_url_host(rest: &str) -> bool {
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && host != "." && host != ".."
}

/// Lock-free, zero-worker-roundtrip link resolver over an immutable `TerminalFrame` snapshot.
/// Runs directly on the GPUI UI thread in <10 microseconds during `Cmd+Hover` and `Cmd+Click`.
pub fn link_at_in_frame(frame: &TerminalFrame, viewport_x: u16, viewport_y: u16) -> Option<HoveredLink> {
    let cols = frame.cols;
    let rows = frame.rows_data.len() as u16;
    if cols == 0 || rows == 0 || viewport_x >= cols || viewport_y >= rows {
        return None;
    }

    // 1. Native OSC 8 hyperlink cached in frame cells.
    if let Some(link_idx) = frame
        .rows_data
        .get(usize::from(viewport_y))
        .and_then(|r| r.cells.get(usize::from(viewport_x)))
        .and_then(|c| c.hyperlink)
        && let Some(url) = frame.hyperlinks.get(usize::from(link_idx))
        && is_allowed_url(url)
    {
        let mut start_row = viewport_y;
        let mut start_col = viewport_x;
        let max_steps = usize::from(cols) * usize::from(MAX_WRAP_SCAN_ROWS);
        let mut steps = 0usize;
        while steps < max_steps {
            let Some((pr, pc)) = prev_cell(start_row, start_col, cols) else {
                break;
            };
            if pr + MAX_WRAP_SCAN_ROWS < viewport_y {
                break;
            }
            let same = frame
                .rows_data
                .get(usize::from(pr))
                .and_then(|r| r.cells.get(usize::from(pc)))
                .is_some_and(|c| c.hyperlink == Some(link_idx));
            if same {
                start_row = pr;
                start_col = pc;
                steps += 1;
            } else {
                break;
            }
        }
        let mut end_row = viewport_y;
        let mut end_col = viewport_x;
        steps = 0;
        while steps < max_steps {
            let Some((nr, nc)) = next_cell(end_row, end_col, cols, rows) else {
                break;
            };
            if nr > viewport_y.saturating_add(MAX_WRAP_SCAN_ROWS) {
                break;
            }
            let same = frame
                .rows_data
                .get(usize::from(nr))
                .and_then(|r| r.cells.get(usize::from(nc)))
                .is_some_and(|c| c.hyperlink == Some(link_idx));
            if same {
                end_row = nr;
                end_col = nc;
                steps += 1;
            } else {
                break;
            }
        }
        let mut spans = Vec::new();
        for row in start_row..=end_row {
            let c0 = if row == start_row { start_col } else { 0 };
            let c1 = if row == end_row { end_col } else { cols - 1 };
            spans.push(LinkSpan {
                row,
                start_col: c0,
                end_col: c1,
            });
        }
        return Some(HoveredLink {
            url: url.clone(),
            spans,
            is_osc8: true,
        });
    }

    // 2. Soft-wrap-aware plain-text URL scan directly on frame rows (+ optional prefix scrolled above row 0).
    let mut first_row = viewport_y;
    while first_row > 0
        && viewport_y - first_row < MAX_WRAP_SCAN_ROWS
        && frame
            .rows_data
            .get(usize::from(first_row))
            .is_some_and(|r| r.wrap_continuation)
    {
        first_row -= 1;
    }
    let mut last_row = viewport_y;
    while last_row + 1 < rows
        && last_row - viewport_y < MAX_WRAP_SCAN_ROWS
        && frame
            .rows_data
            .get(usize::from(last_row))
            .is_some_and(|r| r.wrapped)
    {
        last_row += 1;
    }

    let mut text = String::new();
    let mut char_cells: Vec<Option<CharCell>> = Vec::new();
    if first_row == 0
        && frame.rows_data.first().is_some_and(|r| r.wrap_continuation)
        && let Some(ref prefix) = frame.wrap_prefix_above
    {
        for ch in prefix.chars() {
            text.push(ch);
            char_cells.push(None);
        }
    }

    for row in first_row..=last_row {
        let Some(row_data) = frame.rows_data.get(usize::from(row)) else {
            break;
        };
        for (col_idx, cell) in row_data.cells.iter().enumerate() {
            if cell.spacer {
                continue;
            }
            let col = col_idx as u16;
            if cell.invisible || cell.text.is_empty() {
                text.push(' ');
                char_cells.push(Some(CharCell {
                    row,
                    col,
                    wide: cell.wide,
                }));
            } else {
                for ch in cell.text.chars() {
                    text.push(ch);
                    char_cells.push(Some(CharCell {
                        row,
                        col,
                        wide: cell.wide,
                    }));
                }
            }
        }
    }

    if last_row + 1 == rows
        && frame.rows_data.last().is_some_and(|r| r.wrapped)
        && let Some(ref suffix) = frame.wrap_suffix_below
    {
        for ch in suffix.chars() {
            text.push(ch);
            char_cells.push(None);
        }
    }

    let total_chars = char_cells.len();
    for (start_char, end_char, url) in scan_plain_urls(&text) {
        // Never open an incomplete URL candidate cut off at a capped off-viewport wrap boundary.
        if (frame.wrap_prefix_truncated && start_char == 0)
            || (frame.wrap_suffix_truncated && end_char == total_chars)
        {
            continue;
        }
        let slice = &char_cells[start_char..end_char];
        let hits = slice.iter().flatten().any(|c| {
            c.row == viewport_y
                && (c.col == viewport_x || (c.wide && c.col.saturating_add(1) == viewport_x))
        });
        if hits {
            let visible_cells: Vec<CharCell> = slice.iter().flatten().copied().collect();
            return Some(HoveredLink {
                url,
                spans: spans_from_cells(&visible_cells, cols),
                is_osc8: false,
            });
        }
    }

    None
}

/// Resolves an OSC 8 hyperlink or soft-wrapped plain-text URL at viewport cell `(x, y)` directly
/// from Ghostty `Terminal` (used by tests & worker-side lookups).
pub(crate) fn link_at(
    term: &Terminal,
    viewport_x: u16,
    viewport_y: u16,
) -> Result<Option<HoveredLink>, Box<dyn std::error::Error + Send + Sync>> {
    let cols = term.cols()?;
    let rows = term.rows()?;
    if cols == 0 || rows == 0 || viewport_x >= cols || viewport_y >= rows {
        return Ok(None);
    }

    if let Some(osc8) = osc8_link_at(term, viewport_x, viewport_y, cols, rows)? {
        return Ok(Some(osc8));
    }

    plain_url_at(term, viewport_x, viewport_y, cols, rows)
}

pub(crate) fn cell_hyperlink_uri(
    term: &Terminal,
    x: u16,
    y: u16,
) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
    let grid_ref = term.grid_ref(Point::Viewport(PointCoordinate {
        x,
        y: u32::from(y),
    }))?;
    if !grid_ref.row()?.has_hyperlink()? || !grid_ref.cell()?.has_hyperlink()? {
        return Ok(None);
    }
    let mut buf = vec![0u8; 256];
    let n = match grid_ref.hyperlink_uri(&mut buf) {
        Ok(n) => n,
        Err(VtError::OutOfSpace { required }) => {
            if required > MAX_HYPERLINK_BYTES {
                return Ok(None);
            }
            buf.resize(required, 0);
            grid_ref.hyperlink_uri(&mut buf)?
        }
        Err(err) => return Err(err.into()),
    };
    if n == 0 {
        return Ok(None);
    }
    let uri = String::from_utf8_lossy(&buf[..n]).trim().to_string();
    Ok(is_allowed_url(&uri).then_some(uri))
}

fn osc8_link_at(
    term: &Terminal,
    x: u16,
    y: u16,
    cols: u16,
    rows: u16,
) -> Result<Option<HoveredLink>, Box<dyn std::error::Error + Send + Sync>> {
    let Some(uri) = cell_hyperlink_uri(term, x, y)? else {
        return Ok(None);
    };

    let mut start_row = y;
    let mut start_col = x;
    let mut steps = 0usize;
    let max_steps = usize::from(cols) * usize::from(MAX_WRAP_SCAN_ROWS);
    while steps < max_steps {
        let Some((prev_r, prev_c)) = prev_cell(start_row, start_col, cols) else {
            break;
        };
        if prev_r + MAX_WRAP_SCAN_ROWS < y {
            break;
        }
        if cell_hyperlink_uri(term, prev_c, prev_r)?.as_deref() == Some(uri.as_str()) {
            start_row = prev_r;
            start_col = prev_c;
            steps += 1;
        } else {
            break;
        }
    }

    let mut end_row = y;
    let mut end_col = x;
    steps = 0;
    while steps < max_steps {
        let Some((next_r, next_c)) = next_cell(end_row, end_col, cols, rows) else {
            break;
        };
        if next_r > y.saturating_add(MAX_WRAP_SCAN_ROWS) {
            break;
        }
        if cell_hyperlink_uri(term, next_c, next_r)?.as_deref() == Some(uri.as_str()) {
            end_row = next_r;
            end_col = next_c;
            steps += 1;
        } else {
            break;
        }
    }

    let mut spans = Vec::new();
    for row in start_row..=end_row {
        let c0 = if row == start_row { start_col } else { 0 };
        let c1 = if row == end_row { end_col } else { cols - 1 };
        spans.push(LinkSpan {
            row,
            start_col: c0,
            end_col: c1,
        });
    }

    Ok(Some(HoveredLink {
        url: uri,
        spans,
        is_osc8: true,
    }))
}

fn prev_cell(row: u16, col: u16, cols: u16) -> Option<(u16, u16)> {
    if col > 0 {
        Some((row, col - 1))
    } else if row > 0 {
        Some((row - 1, cols - 1))
    } else {
        None
    }
}

fn next_cell(row: u16, col: u16, cols: u16, rows: u16) -> Option<(u16, u16)> {
    if col + 1 < cols {
        Some((row, col + 1))
    } else if row + 1 < rows {
        Some((row + 1, 0))
    } else {
        None
    }
}

#[derive(Clone, Copy)]
struct CharCell {
    row: u16,
    col: u16,
    wide: bool,
}

fn plain_url_at(
    term: &Terminal,
    target_x: u16,
    target_y: u16,
    cols: u16,
    rows: u16,
) -> Result<Option<HoveredLink>, Box<dyn std::error::Error + Send + Sync>> {
    let mut first_row = target_y;
    while first_row > 0 && target_y - first_row < MAX_WRAP_SCAN_ROWS {
        let g = term.grid_ref(Point::Viewport(PointCoordinate {
            x: 0,
            y: u32::from(first_row),
        }))?;
        if g.row()?.is_wrap_continuation()? {
            first_row -= 1;
        } else {
            break;
        }
    }

    let mut last_row = target_y;
    while last_row + 1 < rows && last_row - target_y < MAX_WRAP_SCAN_ROWS {
        let g = term.grid_ref(Point::Viewport(PointCoordinate {
            x: 0,
            y: u32::from(last_row),
        }))?;
        if g.row()?.is_wrapped()? {
            last_row += 1;
        } else {
            break;
        }
    }

    let mut text = String::new();
    let mut char_cells: Vec<CharCell> = Vec::new();
    let mut grapheme_buf = [char::default(); 32];

    for row in first_row..=last_row {
        for col in 0..cols {
            let g = term.grid_ref(Point::Viewport(PointCoordinate {
                x: col,
                y: u32::from(row),
            }))?;
            let cell = g.cell()?;
            let wide_kind = cell.wide()?;
            if matches!(wide_kind, CellWide::SpacerHead | CellWide::SpacerTail) {
                continue;
            }
            let is_wide = wide_kind == CellWide::Wide;
            let invisible = cell.has_styling()? && g.style()?.invisible;
            if invisible || !cell.has_text()? {
                text.push(' ');
                char_cells.push(CharCell {
                    row,
                    col,
                    wide: false,
                });
            } else {
                match g.graphemes(&mut grapheme_buf) {
                    Ok(n) if n > 0 => {
                        for &ch in &grapheme_buf[..n] {
                            text.push(ch);
                            char_cells.push(CharCell {
                                row,
                                col,
                                wide: is_wide,
                            });
                        }
                    }
                    Ok(_) => {
                        text.push(' ');
                        char_cells.push(CharCell {
                            row,
                            col,
                            wide: false,
                        });
                    }
                    Err(VtError::OutOfSpace { required }) => {
                        let mut dyn_buf = vec![char::default(); required];
                        let n = g.graphemes(&mut dyn_buf)?;
                        for &ch in &dyn_buf[..n] {
                            text.push(ch);
                            char_cells.push(CharCell {
                                row,
                                col,
                                wide: is_wide,
                            });
                        }
                    }
                    Err(err) => return Err(err.into()),
                }
            }
        }
    }

    for (start_char, end_char, url) in scan_plain_urls(&text) {
        let slice = &char_cells[start_char..end_char];
        let hits = slice.iter().any(|c| {
            c.row == target_y
                && (c.col == target_x || (c.wide && c.col.saturating_add(1) == target_x))
        });
        if hits {
            return Ok(Some(HoveredLink {
                url,
                spans: spans_from_cells(slice, cols),
                is_osc8: false,
            }));
        }
    }

    Ok(None)
}

fn spans_from_cells(cells: &[CharCell], cols: u16) -> Vec<LinkSpan> {
    let mut spans: Vec<LinkSpan> = Vec::new();
    for &c in cells {
        let end_col = if c.wide {
            c.col.saturating_add(1).min(cols.saturating_sub(1))
        } else {
            c.col
        };
        if let Some(last) = spans.last_mut()
            && last.row == c.row
            && c.col <= last.end_col.saturating_add(1)
        {
            last.end_col = last.end_col.max(end_col);
        } else {
            spans.push(LinkSpan {
                row: c.row,
                start_col: c.col,
                end_col,
            });
        }
    }
    spans
}

/// Scans a logical text line for allowed plain-text URLs (`https://`, `http://`, `mailto:`).
/// Returns `(start_char_idx, end_char_idx_exclusive, url)` tuples.
pub(crate) fn scan_plain_urls(text: &str) -> Vec<(usize, usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < chars.len() {
        let Some(scheme_len) = match_scheme_at(&chars, i) else {
            i += 1;
            continue;
        };
        if i > 0 && chars[i - 1].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let mut end = i + scheme_len;
        while end < chars.len() && !is_url_delimiter(chars[end]) {
            end += 1;
        }
        end = trim_trailing_punctuation(&chars, i, end);
        if end > i + scheme_len {
            let candidate: String = chars[i..end].iter().collect();
            if is_allowed_url(&candidate) {
                out.push((i, end, candidate));
                i = end;
                continue;
            }
        }
        i += 1;
    }

    out
}

fn match_scheme_at(chars: &[char], idx: usize) -> Option<usize> {
    for scheme in ["https://", "http://", "mailto:"] {
        let len = scheme.len();
        if idx + len <= chars.len()
            && chars[idx..idx + len]
                .iter()
                .zip(scheme.chars())
                .all(|(&a, b)| a.to_ascii_lowercase() == b)
        {
            return Some(len);
        }
    }
    None
}

pub(crate) fn is_url_delimiter(c: char) -> bool {
    c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '\'' | '`')
}

fn trim_trailing_punctuation(chars: &[char], start: usize, mut end: usize) -> usize {
    while end > start {
        let last = chars[end - 1];
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?') {
            end -= 1;
            continue;
        }
        let pair = match last {
            ')' => Some(('(', ')')),
            ']' => Some(('[', ']')),
            '}' => Some(('{', '}')),
            _ => None,
        };
        if let Some((open, close)) = pair {
            let opens = chars[start..end].iter().filter(|&&c| c == open).count();
            let closes = chars[start..end].iter().filter(|&&c| c == close).count();
            if closes > opens {
                end -= 1;
                continue;
            }
        }
        break;
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_permits_only_http_https_mailto() {
        assert!(is_allowed_url("https://example.com/path?a=1#frag"));
        assert!(is_allowed_url("http://localhost:8080/health"));
        assert!(is_allowed_url("mailto:ceo@prepor.ru"));
        assert!(!is_allowed_url("file:///etc/passwd"));
        assert!(!is_allowed_url("javascript:alert(1)"));
        assert!(!is_allowed_url("ssh://host"));
        assert!(!is_allowed_url("https://"));
        assert!(!is_allowed_url("https://bad url.com"));
        assert!(!is_allowed_url("mailto:@invalid"));
    }

    #[test]
    fn plain_url_scanner_strips_unbalanced_punctuation_and_keeps_balanced_parens() {
        let hits = scan_plain_urls(
            "See (https://en.wikipedia.org/wiki/Rust_(programming_language)), or mailto:a@b.dev.",
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].2,
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(hits[1].2, "mailto:a@b.dev");
    }
}
