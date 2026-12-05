//! Case-insensitive text search over Ghostty's scrollback and active screen.
//!
//! Formats the full retained scrollback and active screen via Ghostty's native Zig
//! `Formatter` (throttled during live streaming), caps retained match storage in-flight
//! (`MAX_SEARCH_MATCHES`), keeps the current match pinned to a `TrackedGridRef`, and never
//! clobbers a user's manual selection during streaming output.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use libghostty_vt::Terminal;
use libghostty_vt::error::Error as VtError;
use libghostty_vt::fmt::{Format, Formatter, FormatterOptions};
use libghostty_vt::screen::{CellWide, Screen, TrackedGridRef};
use libghostty_vt::selection::Selection;
use libghostty_vt::terminal::{Point, PointCoordinate, PointSpace, ScrollViewport};

pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Maximum retained match entries per scan so 1-char queries on 10 MiB stay bounded in RAM.
const MAX_SEARCH_MATCHES: usize = 10_000;
/// Minimum interval between automatic streaming rescans while output is arriving.
const STREAM_RESCAN_COOLDOWN: Duration = Duration::from_millis(350);

/// One non-overlapping match in screen coordinates (row counted from top of scrollback).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Match {
    pub row: u32,
    pub start: u32,
    pub end: u32,
}

struct Anchor {
    cell: TrackedGridRef,
    screen: Screen,
}

pub(crate) struct Search {
    needle: Vec<char>,
    pub matches: Vec<Match>,
    pub current: Option<usize>,
    anchor: Option<Anchor>,
    pub dirty: bool,
    last_scan: Option<Instant>,
}

/// Length-preserving Unicode lowercase fold so folded character offsets map 1:1 back to row offsets.
pub(crate) fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

/// Result of a Find rescan on the terminal's selection state.
pub(crate) enum RescanSelection {
    Unchanged,
    Selected(TrackedGridRef, TrackedGridRef),
    Cleared,
}

/// Scans every `\n`-delimited row for non-overlapping case-insensitive matches across the
/// full scrollback + screen, capping peak allocation in-flight at `MAX_SEARCH_MATCHES`.
pub(crate) fn scan_with_base(text: &str, needle: &[char], base_row: u32) -> Vec<Match> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut matches: VecDeque<Match> = VecDeque::with_capacity(MAX_SEARCH_MATCHES.min(1024));
    let mut line_chars = Vec::new();
    for (row, line) in text.split('\n').enumerate() {
        line_chars.clear();
        line_chars.extend(line.chars().map(fold));
        let mut i = 0;
        while i + needle.len() <= line_chars.len() {
            if line_chars[i..i + needle.len()] == needle[..] {
                if matches.len() == MAX_SEARCH_MATCHES {
                    matches.pop_front();
                }
                matches.push_back(Match {
                    row: base_row.saturating_add(row as u32),
                    start: i as u32,
                    end: (i + needle.len()) as u32,
                });
                i += needle.len();
            } else {
                i += 1;
            }
        }
    }
    matches.into_iter().collect()
}

/// Prefix sums of character units per cell (0 for wide spacers, >=1 for every regular/wide cell).
pub(crate) fn starts(units: impl Iterator<Item = u32>) -> Vec<u32> {
    let mut at = 0u32;
    let mut out = Vec::new();
    for unit in units {
        out.push(at);
        at += unit;
    }
    out.push(at);
    out
}

/// Maps a character offset in Ghostty's formatted plain line back to its grid column.
pub(crate) fn cell_at(starts: &[u32], ch_offset: u32) -> u16 {
    let after = starts.partition_point(|&s| s <= ch_offset);
    after.saturating_sub(1).min(starts.len().saturating_sub(2)) as u16
}

impl Search {
    pub fn new() -> Self {
        Self {
            needle: Vec::new(),
            matches: Vec::new(),
            current: None,
            anchor: None,
            dirty: true,
            last_scan: None,
        }
    }

    pub fn set_needle(&mut self, query: &str) {
        self.needle = query.chars().map(fold).collect();
        self.dirty = true;
    }

    pub fn is_empty(&self) -> bool {
        self.needle.is_empty()
    }

    pub fn should_rescan_now(&self) -> bool {
        if !self.dirty || self.needle.is_empty() {
            return false;
        }
        self.last_scan
            .is_none_or(|t| t.elapsed() >= STREAM_RESCAN_COOLDOWN)
    }

    /// Rescans the retained scrollback + active screen. When `allow_select` is `false`
    /// (streaming background refresh while the user owns a manual selection), matches and
    /// highlight indices update without clobbering the terminal's active selection.
    pub fn rescan(&mut self, term: &Terminal, allow_select: bool) -> Result<RescanSelection> {
        self.dirty = false;
        self.last_scan = Some(Instant::now());
        self.matches.clear();
        self.current = None;
        if self.needle.is_empty() {
            if self.anchor.take().is_some() && allow_select {
                term.set_selection(None)?;
                return Ok(RescanSelection::Cleared);
            }
            return Ok(RescanSelection::Unchanged);
        }

        let total_rows = term.total_rows()?;
        let cols = term.cols()?;
        if total_rows == 0 || cols == 0 {
            if self.anchor.take().is_some() && allow_select {
                term.set_selection(None)?;
                return Ok(RescanSelection::Cleared);
            }
            return Ok(RescanSelection::Unchanged);
        }

        // Format full retained scrollback + active screen via native Zig Formatter (throttled
        // to 350ms during streaming so older retained/scrolled lines remain 100% searchable!).
        let options = FormatterOptions::new()
            .with_format(Format::Plain)
            .with_unwrap(false)
            .with_trim(true);
        let text_bytes = Formatter::new(term, options)?.format_alloc(None)?;

        self.matches = scan_with_base(&String::from_utf8_lossy(&text_bytes), &self.needle, 0);

        let screen = term.active_screen()?;
        let anchored = match &self.anchor {
            Some(anchor) if anchor.screen == screen => anchor.cell.point(PointSpace::Screen)?,
            _ => None,
        };
        if let Some(cell) = anchored {
            let lo = self.matches.partition_point(|m| m.row < cell.y);
            let hi = self.matches.partition_point(|m| m.row <= cell.y);
            if lo < hi {
                let starts = char_starts(term, cell.y)?;
                self.current =
                    (lo..hi).find(|&i| cell_at(&starts, self.matches[i].start) == cell.x);
            }
        }
        let mut selection_event = RescanSelection::Unchanged;
        if self.current.is_none() {
            self.current = self.default_current(term)?;
            if allow_select {
                match self.current {
                    Some(i) => {
                        if let Some((a, b)) = self.select(term, i)? {
                            selection_event = RescanSelection::Selected(a, b);
                        }
                    }
                    None => {
                        if self.anchor.take().is_some() {
                            term.set_selection(None)?;
                            selection_event = RescanSelection::Cleared;
                        }
                    }
                }
            }
        }
        Ok(selection_event)
    }

    /// Picks the newest match on or above the visible viewport (or the first match below it).
    fn default_current(&self, term: &Terminal) -> Result<Option<usize>> {
        if self.matches.is_empty() {
            return Ok(None);
        }
        let bar = term.scrollbar()?;
        let bottom = bar.offset + bar.len;
        let above = self.matches.partition_point(|m| u64::from(m.row) < bottom);
        Ok(Some(above.saturating_sub(1)))
    }

    pub fn step(
        &mut self,
        term: &mut Terminal,
        older: bool,
    ) -> Result<Option<(TrackedGridRef, TrackedGridRef)>> {
        if self.dirty {
            self.rescan(term, false)?;
        }
        let n = self.matches.len();
        if n == 0 {
            return Ok(None);
        }
        let i = match self.current {
            Some(i) if older => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
            None => self.default_current(term)?.unwrap_or(0),
        };
        self.go_to(term, i)
    }

    pub fn go_to(
        &mut self,
        term: &mut Terminal,
        i: usize,
    ) -> Result<Option<(TrackedGridRef, TrackedGridRef)>> {
        let Some(&m) = self.matches.get(i) else {
            return Ok(None);
        };
        let range = self.select(term, i)?;
        let bar = term.scrollbar()?;
        let row = u64::from(m.row);
        if row < bar.offset || row >= bar.offset + bar.len {
            let top = row.saturating_sub(bar.len / 2);
            term.scroll_viewport(ScrollViewport::Row(top as usize));
        }
        Ok(range)
    }

    fn select(
        &mut self,
        term: &Terminal,
        i: usize,
    ) -> Result<Option<(TrackedGridRef, TrackedGridRef)>> {
        let Some(&m) = self.matches.get(i) else {
            return Ok(None);
        };
        self.current = Some(i);
        let starts = char_starts(term, m.row)?;
        let x0 = cell_at(&starts, m.start);
        let x1 = cell_at(&starts, m.end.saturating_sub(1).max(m.start));
        let p0 = Point::Screen(PointCoordinate { x: x0, y: m.row });
        let p1 = Point::Screen(PointCoordinate { x: x1, y: m.row });
        let start = term.grid_ref(p0)?;
        let end = term.grid_ref(p1)?;
        term.set_selection(Some(&Selection::new(start, end, false)))?;
        self.anchor = Some(Anchor {
            cell: term.track_grid_ref(p0)?,
            screen: term.active_screen()?,
        });
        Ok(Some((term.track_grid_ref(p0)?, term.track_grid_ref(p1)?)))
    }

    pub fn on_row(&self, row: u32) -> std::ops::Range<usize> {
        let lo = self.matches.partition_point(|m| m.row < row);
        let hi = self.matches.partition_point(|m| m.row <= row);
        lo..hi
    }
}

fn char_starts(term: &Terminal, row: u32) -> Result<Vec<u32>> {
    let cols = term.cols()?;
    let mut buf = [char::default(); 32];
    let mut units = Vec::with_capacity(usize::from(cols));
    for x in 0..cols {
        let grid_ref = term.grid_ref(Point::Screen(PointCoordinate { x, y: row }))?;
        let cell = grid_ref.cell()?;
        let unit = match cell.wide()? {
            CellWide::SpacerHead | CellWide::SpacerTail => 0,
            _ if !cell.has_text()? => 1,
            _ => match grid_ref.graphemes(&mut buf) {
                Ok(n) => n.max(1) as u32,
                Err(VtError::OutOfSpace { required }) => required as u32,
                Err(error) => return Err(error.into()),
            },
        };
        units.push(unit);
    }
    Ok(starts(units.into_iter()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scanning_is_case_insensitive_and_non_overlapping() {
        let needle: Vec<char> = "aa".chars().map(fold).collect();
        assert_eq!(
            scan_with_base("xAaaa\n\naA", &needle, 10),
            vec![
                Match {
                    row: 10,
                    start: 1,
                    end: 3,
                },
                Match {
                    row: 10,
                    start: 3,
                    end: 5,
                },
                Match {
                    row: 12,
                    start: 0,
                    end: 2,
                },
            ]
        );
    }

    #[test]
    fn cell_at_maps_wide_and_combining_graphemes_accurately() {
        let s = starts([1, 2, 0, 3].into_iter());
        assert_eq!(cell_at(&s, 0), 0);
        assert_eq!(cell_at(&s, 1), 1);
        assert_eq!(cell_at(&s, 2), 1);
        assert_eq!(cell_at(&s, 3), 3);
        assert_eq!(cell_at(&s, 5), 3);
    }
}
