//! Ghostty VT engine wrapper: manages a single terminal's VT state, light ANSI palette,
//! mouse/keyboard/paste encoding, bounded search, lock-free frame hyperlink metadata,
//! SGR-8-redacted bounded reads, and cached snapshots.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use libghostty_vt::error::Error as VtError;
use libghostty_vt::fmt::Format;
use libghostty_vt::render::{CellIterator, CursorVisualStyle, RowIterator};
use libghostty_vt::screen::{CellWide, Screen, TrackedGridRef};
use libghostty_vt::selection::{FormatOptions, SelectLineOptions, SelectWordOptions, Selection};
use libghostty_vt::style::{RgbColor, Style, Underline};
use libghostty_vt::terminal::{
    ColorScheme, ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, DeviceType,
    Mode as VtMode, Point, PointCoordinate, PointSpace, PrimaryDeviceAttributes, ScrollViewport,
    SecondaryDeviceAttributes, SizeReportSize, TertiaryDeviceAttributes,
};
use libghostty_vt::{RenderState, Terminal, TerminalOptions, focus, key, mouse, paste};
use portable_pty::PtySize;

use crate::links::{self, HoveredLink};
use crate::palette::{LIGHT_BG_FOCUSED, LIGHT_CURSOR, LIGHT_FG, light_ansi_palette};
use crate::process::{Output, Process, WakeCallback};
use crate::search::{RescanSelection, Search, cell_at, starts};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// 10 MiB scrollback byte budget (note: `libghostty-vt 0.2.1` `max_scrollback` is bytes,
/// not lines; 10 MiB matches Ghostty's own default and comfortably retains 4,000-10,000+ lines).
pub const MAX_SCROLLBACK_BYTES: usize = 10 * 1024 * 1024;

/// Maximum bytes read for `terminal.read` agent tool responses.
pub const MAX_READ_BYTES: usize = 64 * 1024;

/// Maximum bytes returned for `PanelContext` (`Cmd+I` / `Shift+Cmd+A`) excerpts.
pub const MAX_CONTEXT_EXCERPT_BYTES: usize = 16 * 1024;

const MAX_COPY_BYTES: usize = 4 * 1024 * 1024;
const MAX_WRAP_EXTRA_ROWS: usize = 16;
const MAX_WRAP_EXTRA_BYTES: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineMode {
    Real,
    Demo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellMark {
    None,
    Match,
    Current,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameCursor {
    pub x: u16,
    pub y: u16,
    pub wide_tail: bool,
    pub style: CursorVisualStyle,
    pub color: RgbColor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollbarInfo {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
}

#[derive(Clone, Debug)]
pub struct FrameCell {
    pub text: String,
    pub fg: RgbColor,
    pub bg: RgbColor,
    pub has_explicit_bg: bool,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub invisible: bool,
    pub strikethrough: bool,
    pub underline: Underline,
    pub wide: bool,
    pub spacer: bool,
    pub selected: bool,
    pub mark: CellMark,
    /// Index into `TerminalFrame::hyperlinks` when this cell carries an allowed OSC 8 URI.
    pub hyperlink: Option<u16>,
}

#[derive(Clone, Debug)]
pub struct FrameRow {
    pub cells: Vec<FrameCell>,
    pub wrapped: bool,
    pub wrap_continuation: bool,
    /// Fast FNV-1a content+style hash so GPUI can reuse shaped line runs across unchanged rows.
    pub hash: u64,
}

#[derive(Clone, Debug)]
pub struct TerminalFrame {
    pub cols: u16,
    pub rows: u16,
    pub rows_data: Vec<FrameRow>,
    pub hyperlinks: Vec<String>,
    /// Wrapped continuation rows scrolled above viewport row 0 (up to 16 rows / 2 KiB) so
    /// plain URLs whose scheme scrolled off the top edge still resolve on `Cmd+Hover`/`Cmd+Click`.
    pub wrap_prefix_above: Option<String>,
    /// True if `wrap_prefix_above` hit its row/byte cap without finding a URL delimiter.
    pub wrap_prefix_truncated: bool,
    /// Wrapped continuation rows scrolled below the bottom viewport row (up to 16 rows / 2 KiB)
    /// so plain URLs whose tail scrolled past the bottom edge still open their complete target.
    pub wrap_suffix_below: Option<String>,
    /// True if `wrap_suffix_below` hit its row/byte cap without finding a URL delimiter.
    pub wrap_suffix_truncated: bool,
    pub cursor: Option<FrameCursor>,
    pub background: RgbColor,
    pub foreground: RgbColor,
    pub mouse_tracking: bool,
    pub alt_screen: bool,
    pub password_input: bool,
    pub scrollbar: ScrollbarInfo,
    pub revision: u64,
}

impl Default for TerminalFrame {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            rows_data: Vec::new(),
            hyperlinks: Vec::new(),
            wrap_prefix_above: None,
            wrap_prefix_truncated: false,
            wrap_suffix_below: None,
            wrap_suffix_truncated: false,
            cursor: None,
            background: LIGHT_BG_FOCUSED,
            foreground: LIGHT_FG,
            mouse_tracking: false,
            alt_screen: false,
            password_input: false,
            scrollbar: ScrollbarInfo {
                total: 24,
                offset: 0,
                len: 24,
            },
            revision: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalReadOutput {
    pub total_rows: usize,
    pub returned_rows: usize,
    pub truncated: bool,
    pub password_input: bool,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalContextExcerpt {
    pub is_selection: bool,
    pub truncated: bool,
    pub password_input: bool,
    pub text: String,
}

#[derive(Clone, Copy, Debug)]
pub struct MouseGeometry {
    pub screen_width: u32,
    pub screen_height: u32,
    pub cell_width: u32,
    pub cell_height: u32,
    pub pad_px: u32,
}

fn pack_size(cols: u16, rows: u16, cell_w: u32, cell_h: u32) -> u64 {
    let cw = u64::from(cell_w.min(u32::from(u16::MAX)) as u16);
    let ch = u64::from(cell_h.min(u32::from(u16::MAX)) as u16);
    u64::from(cols) | (u64::from(rows) << 16) | (cw << 32) | (ch << 48)
}

fn unpack_size(packed: u64) -> SizeReportSize {
    SizeReportSize {
        columns: (packed & 0xFFFF) as u16,
        rows: ((packed >> 16) & 0xFFFF) as u16,
        cell_width: ((packed >> 32) & 0xFFFF) as u32,
        cell_height: ((packed >> 48) & 0xFFFF) as u32,
    }
}

pub struct TerminalEngine {
    pub(crate) term: Terminal<'static, 'static>,
    render: RenderState<'static>,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
    key_encoder: key::Encoder<'static>,
    mouse_encoder: mouse::Encoder<'static>,
    process: Option<Process>,
    size: PtySize,
    cell_px: (u32, u32),
    packed_size: Arc<AtomicU64>,
    state: String,
    command: String,
    cwd: PathBuf,
    last_osc7_raw: String,
    cached_osc7_cwd: Option<PathBuf>,
    done: bool,
    demo: bool,
    demo_line: String,
    anchor: Option<TrackedGridRef>,
    selection_range: Option<(TrackedGridRef, TrackedGridRef)>,
    selection_screen: Option<Screen>,
    last_active_screen: Screen,
    esc_watch: EscWatch,
    has_manual_selection: bool,
    selection_changed_by_search: bool,
    search: Option<Search>,
    revision: u64,
    output_seq: u64,
    on_wake: WakeCallback,
}

impl TerminalEngine {
    pub fn new(
        mode: EngineMode,
        cols: u16,
        rows: u16,
        cwd: Option<&Path>,
        on_wake: WakeCallback,
    ) -> Result<Self> {
        let mut engine = Self::empty(cols, rows, on_wake.clone())?;
        let launch_cwd = cwd
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));
        engine.cwd = launch_cwd.clone();

        match mode {
            EngineMode::Real => {
                let process = Process::spawn_at(engine.size, Some(&launch_cwd), on_wake)?;
                let outgoing = process.outgoing_queue();
                engine.term.on_pty_write(move |_, bytes| {
                    // Routed to the bounded discardable VT reply lane so DSR/DA floods can
                    // never starve user input or grow memory unboundedly.
                    outgoing.push_vt_reply(bytes.to_vec());
                })?;
                engine.process = Some(process);
            }
            EngineMode::Demo => {
                engine.demo = true;
                engine.command = "demo shell".into();
                engine.term.vt_write(
                    b"\x1b[1msuperapp terminal\x1b[0m\r\n\r\nDemo shell: try echo, clear, stty size, or exit.\r\n\r\n\x1b[32m$\x1b[0m ",
                );
            }
        }
        Ok(engine)
    }

    pub fn empty(cols: u16, rows: u16, on_wake: WakeCallback) -> Result<Self> {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let mut term = Terminal::new(TerminalOptions {
            cols,
            rows,
            max_scrollback: MAX_SCROLLBACK_BYTES,
        })?;
        term.set_default_fg_color(Some(LIGHT_FG))?;
        term.set_default_bg_color(Some(LIGHT_BG_FOCUSED))?;
        term.set_default_cursor_color(Some(LIGHT_CURSOR))?;
        term.set_default_color_palette(Some(light_ansi_palette()))?;

        // Report Light color scheme to TUIs querying `CSI ? 996 n` (DEC 2031).
        term.on_color_scheme(|_| Some(ColorScheme::Light))?;
        term.on_xtversion(|_| Some(concat!("superapp ", env!("CARGO_PKG_VERSION"))))?;
        term.on_device_attributes(|_| {
            Some(DeviceAttributes {
                primary: PrimaryDeviceAttributes::new(
                    ConformanceLevel::VT420,
                    &[
                        DeviceAttributeFeature::COLUMNS_132,
                        DeviceAttributeFeature::ANSI_COLOR,
                    ],
                ),
                secondary: SecondaryDeviceAttributes {
                    device_type: DeviceType::VT420,
                    firmware_version: 100,
                    rom_cartridge: 0,
                },
                tertiary: TertiaryDeviceAttributes { unit_id: 0 },
            })
        })?;

        let packed_size = Arc::new(AtomicU64::new(pack_size(cols, rows, 8, 18)));
        let size_ref = Arc::clone(&packed_size);
        term.on_size(move |_| Some(unpack_size(size_ref.load(Ordering::Relaxed))))?;

        Ok(Self {
            term,
            render: RenderState::new()?,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            key_encoder: key::Encoder::new()?,
            mouse_encoder: mouse::Encoder::new()?,
            process: None,
            size: PtySize {
                cols,
                rows,
                pixel_width: 0,
                pixel_height: 0,
            },
            cell_px: (8, 18),
            packed_size,
            state: String::new(),
            command: "shell".into(),
            cwd: std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/")),
            last_osc7_raw: String::new(),
            cached_osc7_cwd: None,
            done: false,
            demo: false,
            demo_line: String::new(),
            anchor: None,
            selection_range: None,
            selection_screen: None,
            last_active_screen: Screen::Primary,
            esc_watch: EscWatch::Ground,
            has_manual_selection: false,
            selection_changed_by_search: false,
            search: None,
            revision: 0,
            output_seq: 0,
            on_wake,
        })
    }

    pub fn title(&self) -> String {
        self.term
            .title()
            .ok()
            .filter(|t| !t.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.command.clone())
    }

    pub fn foreground_command(&self) -> &str {
        &self.command
    }

    fn refresh_osc7_cache(&mut self) {
        let raw = self.term.pwd().unwrap_or("");
        if raw != self.last_osc7_raw {
            self.last_osc7_raw = raw.to_string();
            // Validate OSC 7 path only once per change (never calls `is_dir()` every frame).
            self.cached_osc7_cwd = parse_osc7_path(raw);
        }
    }

    pub fn cwd(&self) -> PathBuf {
        if let Some(ref parsed) = self.cached_osc7_cwd {
            return parsed.clone();
        }
        self.cwd.clone()
    }

    pub fn cols(&self) -> u16 {
        self.size.cols
    }

    pub fn rows(&self) -> u16 {
        self.size.rows
    }

    pub fn finished(&self) -> bool {
        self.done
    }

    pub fn status(&self) -> Option<&str> {
        self.done
            .then_some(self.state.as_str())
            .filter(|s| !s.is_empty())
    }

    pub fn is_password_input(&mut self) -> bool {
        let vt_pw = self
            .render
            .update(&self.term)
            .and_then(|s| s.cursor_password_input())
            .unwrap_or(false);
        vt_pw || self.process.as_ref().is_some_and(Process::is_password_input)
    }

    pub fn is_alt_screen(&self) -> bool {
        self.term
            .active_screen()
            .is_ok_and(|s| s == Screen::Alternate)
    }

    pub fn is_foreground_child_running(&self) -> bool {
        self.process
            .as_ref()
            .is_some_and(Process::is_foreground_child_running)
    }

    pub fn output_seq(&self) -> u64 {
        self.output_seq
    }

    /// Validates and injects an agent-approved command into the live interactive shell.
    /// Refuses when the session has exited, is inside a full-screen alternate-screen TUI
    /// (`nvim`, `btop`, `less`, etc.), is awaiting hidden password input, or contains raw
    /// control characters (anything other than printable text, `\t`, or `\n`).
    pub fn exec_command(&mut self, command: &str, enter: bool) -> std::result::Result<(), String> {
        if command.is_empty() {
            return Err("Command must not be empty.".into());
        }
        if command.len() > 8192 {
            return Err("Command exceeds maximum allowed length (8192 bytes).".into());
        }
        if let Some(bad) = command
            .chars()
            .find(|&c| c.is_control() && c != '\t' && c != '\n')
        {
            return Err(format!(
                "Command contains disallowed control character (U+{:04X}); only printable text, tabs, and newlines are allowed.",
                bad as u32
            ));
        }
        if self.done {
            return Err(
                "Terminal session has already exited (open a new terminal or restart it first)."
                    .into(),
            );
        }
        if self.is_alt_screen() {
            let fg = self.foreground_command();
            return Err(format!(
                "Terminal is currently running a full-screen TUI app ('{fg}' in alternate screen); open a fresh terminal with terminal.open instead of typing into an interactive TUI."
            ));
        }
        if self.is_password_input() {
            return Err(
                "Terminal is waiting for hidden password input; refusing to inject commands.".into(),
            );
        }

        if command.contains('\n') {
            self.text(command, true).map_err(|e| e.to_string())?;
            if enter {
                self.write(b"\r".to_vec()).map_err(|e| e.to_string())?;
            }
        } else {
            let mut bytes = Vec::with_capacity(command.len() + usize::from(enter));
            bytes.extend_from_slice(command.as_bytes());
            if enter {
                bytes.push(b'\r');
            }
            self.write(bytes).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Drains up to 16 bounded PTY output chunks (<= 256 KiB) without monopolizing the worker.
    /// Returns `(changed, more_pending)`.
    pub fn poll(&mut self) -> (bool, bool) {
        if let Some(process) = &self.process {
            process.dirty.store(false, Ordering::Release);
        } else {
            return (false, false);
        }
        let mut changed = false;
        let mut drained = false;
        let mut saw_screen_reset_seq = false;
        for _ in 0..16 {
            let output = match self.process.as_ref().map(Process::try_recv_output) {
                Some(Ok(out)) => out,
                _ => {
                    drained = true;
                    break;
                }
            };
            changed = true;
            match output {
                Output::Ready => self.state.clear(),
                Output::Data(bytes) => {
                    self.output_seq = self.output_seq.wrapping_add(1);
                    if self.feed_vt_bytes(&bytes) {
                        saw_screen_reset_seq = true;
                    }
                    if self.selection_range.is_some() {
                        self.sync_selection_validity();
                    }
                }
                Output::Foreground(name) => self.command = name,
                Output::Cwd(dir) => self.cwd = dir,
                Output::Error(error) => {
                    self.state = error;
                    self.done = true;
                }
                Output::Exited(status) => {
                    self.state = format!("exited: {status}");
                    self.done = true;
                }
            }
        }
        if !drained {
            (self.on_wake)();
        }
        if changed {
            if saw_screen_reset_seq && self.selection_range.is_some() && !self.vt_selection_live() {
                self.anchor = None;
                self.selection_range = None;
                self.selection_screen = None;
                self.has_manual_selection = false;
            }
            self.sync_selection_validity();
            self.refresh_osc7_cache();
            self.touched();
        }
        (changed, !drained)
    }

    /// Feeds raw PTY bytes into Ghostty VT while advancing the stream-aware `EscWatch`
    /// state machine across arbitrary chunk boundaries (catching `ESC c` RIS and any
    /// combined or split `ESC [ ? ... h/l` private-mode sequence such as `ESC[?25;1049h`).
    pub(crate) fn feed_vt_bytes(&mut self, bytes: &[u8]) -> bool {
        let triggered = self.esc_watch.scan(bytes);
        self.term.vt_write(bytes);
        if triggered && self.selection_range.is_some() && !self.vt_selection_live() {
            self.anchor = None;
            self.selection_range = None;
            self.selection_screen = None;
            self.has_manual_selection = false;
        }
        triggered
    }

    /// Probes Ghostty's own internal selection presence (returns `false` when VT cleared
    /// selection internally via `RIS` (`ESC c`) or a same-chunk alt-screen round-trip).
    fn vt_selection_live(&self) -> bool {
        let opts = FormatOptions::new().with_emit_format(Format::Plain);
        !matches!(self.term.format_selection_buf(opts, &mut []), Ok(None))
    }

    /// Invalidates cached selection tracking whenever the active screen switches (e.g.
    /// primary <-> alternate screen) or Ghostty drops/evicts tracked selection endpoints.
    fn sync_selection_validity(&mut self) {
        let current = self.term.active_screen().unwrap_or(Screen::Primary);
        if current != self.last_active_screen {
            self.last_active_screen = current;
            let _ = self.term.set_selection(None);
            self.anchor = None;
            self.selection_range = None;
            self.selection_screen = None;
            self.has_manual_selection = false;
            return;
        }
        if self.selection_range.is_some() && !self.has_selection() {
            let _ = self.term.set_selection(None);
            self.anchor = None;
            self.selection_range = None;
            self.selection_screen = None;
            self.has_manual_selection = false;
        }
    }

    fn touched(&mut self) {
        if let Some(search) = &mut self.search {
            search.dirty = true;
        }
    }

    pub fn has_pending_search_rescan(&self) -> bool {
        self.search.as_ref().is_some_and(|s| s.dirty && !s.is_empty())
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_w: u32, cell_h: u32) -> Result<bool> {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let cell_w = cell_w.max(1);
        let cell_h = cell_h.max(1);
        let size = PtySize {
            cols,
            rows,
            pixel_width: (u32::from(cols) * cell_w).min(u32::from(u16::MAX)) as u16,
            pixel_height: (u32::from(rows) * cell_h).min(u32::from(u16::MAX)) as u16,
        };
        if size == self.size && self.cell_px == (cell_w, cell_h) {
            return Ok(false);
        }
        self.term.resize(size.cols, size.rows, cell_w, cell_h)?;
        self.size = size;
        self.cell_px = (cell_w, cell_h);
        self.packed_size.store(
            pack_size(cols, rows, cell_w, cell_h),
            Ordering::Relaxed,
        );
        self.touched();
        if !self.done
            && let Some(process) = &self.process
        {
            process.resize(size);
        }
        Ok(true)
    }

    /// Clears scrollback and visible screen on the main screen only (no-op on alt-screen TUIs)
    /// and nudges the shell with `Ctrl+L` so the prompt redraws cleanly.
    pub fn clear_scrollback(&mut self) -> Result<()> {
        let alt_screen = self
            .term
            .active_screen()
            .is_ok_and(|s| s == Screen::Alternate);
        if alt_screen {
            return Ok(());
        }
        self.term.vt_write(b"\x1b[3J\x1b[2J\x1b[H");
        self.clear_selection()?;
        self.touched();
        if !self.done {
            if let Some(process) = &self.process {
                process.write_user(vec![0x0c]);
            } else if self.demo {
                self.demo_line.clear();
                self.term.vt_write(b"\x1b[32m$\x1b[0m ");
            }
        }
        Ok(())
    }

    pub fn frame(&mut self) -> Result<TerminalFrame> {
        self.sync_selection_validity();
        // Throttled background Find rescan that never clobbers manual selections.
        let allow_select = !self.has_manual_selection;
        if let Some(search) = &mut self.search
            && search.should_rescan_now()
        {
            match search.rescan(&self.term, allow_select)? {
                RescanSelection::Selected(a, b) => {
                    self.selection_range = Some((a, b));
                    self.selection_screen = self.term.active_screen().ok();
                    self.selection_changed_by_search = true;
                }
                RescanSelection::Cleared => {
                    self.selection_range = None;
                    self.selection_screen = None;
                    self.selection_changed_by_search = true;
                }
                RescanSelection::Unchanged => {}
            }
        }
        let mut frame = self.snapshot()?;
        self.mark(&mut frame.rows_data)?;
        for row in &mut frame.rows_data {
            row.hash = hash_row(&row.cells);
        }
        self.revision = self.revision.wrapping_add(1);
        frame.revision = self.revision;
        Ok(frame)
    }

    fn snapshot(&mut self) -> Result<TerminalFrame> {
        self.refresh_osc7_cache();
        let snapshot = self.render.update(&self.term)?;
        let colors = snapshot.colors()?;
        let default_bg = colors.background;
        let default_fg = colors.foreground;
        let cols = snapshot.cols()?;
        let row_count = snapshot.rows()?;
        let password_vt = snapshot.cursor_password_input().unwrap_or(false);
        let cursor = if snapshot.cursor_visible()? {
            snapshot.cursor_viewport()?.map(|cv| FrameCursor {
                x: cv.x,
                y: cv.y,
                wide_tail: cv.at_wide_tail,
                style: snapshot
                    .cursor_visual_style()
                    .unwrap_or(CursorVisualStyle::Block),
                color: colors.cursor.unwrap_or(default_fg),
            })
        } else {
            None
        };

        let mut rows = self.rows.update(&snapshot)?;
        let mut rows_data = Vec::with_capacity(usize::from(row_count));
        let mut hyperlinks: Vec<String> = Vec::new();
        let mut link_dedup: HashMap<String, u16> = HashMap::new();

        let mut y: u16 = 0;
        while let Some(row) = rows.next() {
            let mut cells = self.cells.update(row)?;
            let mut line = Vec::with_capacity(usize::from(cols));
            let (wrapped, wrap_continuation, row_has_links) = match self.term.grid_ref(
                Point::Viewport(PointCoordinate {
                    x: 0,
                    y: u32::from(y),
                }),
            ) {
                Ok(g) => match g.row() {
                    Ok(r) => (
                        r.is_wrapped().unwrap_or(false),
                        r.is_wrap_continuation().unwrap_or(false),
                        r.has_hyperlink().unwrap_or(false),
                    ),
                    Err(_) => (false, false, false),
                },
                Err(_) => (false, false, false),
            };

            let mut x: u16 = 0;
            while let Some(cell) = cells.next() {
                let style: Style = cell.style()?;
                let raw_fg = cell.fg_color()?;
                let raw_bg = cell.bg_color()?;
                let mut fg = raw_fg.unwrap_or(default_fg);
                let mut bg = raw_bg.unwrap_or(default_bg);
                let mut has_explicit_bg = raw_bg.is_some();
                if style.inverse {
                    std::mem::swap(&mut fg, &mut bg);
                    has_explicit_bg = true;
                }
                let raw_cell = cell.raw_cell()?;
                let wide = raw_cell.wide()?;
                let mut text = String::new();
                if !matches!(wide, CellWide::SpacerHead | CellWide::SpacerTail) {
                    cell.graphemes_utf8(&mut text)?;
                }
                let hyperlink = if row_has_links && raw_cell.has_hyperlink().unwrap_or(false) {
                    links::cell_hyperlink_uri(&self.term, x, y)
                        .ok()
                        .flatten()
                        .and_then(|uri| {
                            if let Some(&idx) = link_dedup.get(&uri) {
                                Some(idx)
                            } else if let Ok(idx) = u16::try_from(hyperlinks.len()) {
                                hyperlinks.push(uri.clone());
                                link_dedup.insert(uri, idx);
                                Some(idx)
                            } else {
                                None
                            }
                        })
                } else {
                    None
                };

                line.push(FrameCell {
                    text,
                    fg,
                    bg,
                    has_explicit_bg,
                    bold: style.bold,
                    italic: style.italic,
                    faint: style.faint,
                    invisible: style.invisible,
                    strikethrough: style.strikethrough,
                    underline: style.underline,
                    wide: wide == CellWide::Wide,
                    spacer: matches!(wide, CellWide::SpacerHead | CellWide::SpacerTail),
                    selected: cell.is_selected()?,
                    mark: CellMark::None,
                    hyperlink,
                });
                x = x.saturating_add(1);
            }
            rows_data.push(FrameRow {
                cells: line,
                wrapped,
                wrap_continuation,
                hash: 0,
            });
            y = y.saturating_add(1);
        }

        let bar = self.term.scrollbar()?;
        let (wrap_prefix_above, wrap_prefix_truncated) =
            if rows_data.first().is_some_and(|r| r.wrap_continuation) && bar.offset > 0 && cols > 0
            {
                self.extract_wrap_prefix_above(bar.offset, cols)
                    .unwrap_or((None, false))
            } else {
                (None, false)
            };
        let viewport_bottom = bar.offset.saturating_add(bar.len);
        let (wrap_suffix_below, wrap_suffix_truncated) =
            if rows_data.last().is_some_and(|r| r.wrapped)
                && viewport_bottom < bar.total
                && cols > 0
            {
                self.extract_wrap_suffix_below(viewport_bottom, bar.total, cols)
                    .unwrap_or((None, false))
            } else {
                (None, false)
            };

        let mouse_tracking = self.term.is_mouse_tracking().unwrap_or(false);
        let alt_screen = self
            .term
            .active_screen()
            .is_ok_and(|s| s == Screen::Alternate);
        let password_input =
            password_vt || self.process.as_ref().is_some_and(Process::is_password_input);

        Ok(TerminalFrame {
            cols,
            rows: row_count,
            rows_data,
            hyperlinks,
            wrap_prefix_above,
            wrap_prefix_truncated,
            wrap_suffix_below,
            wrap_suffix_truncated,
            cursor,
            background: default_bg,
            foreground: default_fg,
            mouse_tracking,
            alt_screen,
            password_input,
            scrollbar: ScrollbarInfo {
                total: bar.total,
                offset: bar.offset,
                len: bar.len,
            },
            revision: 0,
        })
    }

    fn extract_wrap_prefix_above(
        &self,
        viewport_top: u64,
        cols: u16,
    ) -> Result<(Option<String>, bool)> {
        let mut parts: Vec<String> = Vec::new();
        let mut cur = viewport_top;
        let mut steps = 0usize;
        let mut total_bytes = 0usize;
        let mut truncated = false;
        while cur > 0 {
            if steps >= MAX_WRAP_EXTRA_ROWS || total_bytes >= MAX_WRAP_EXTRA_BYTES {
                truncated = true;
                break;
            }
            cur -= 1;
            let Ok(row_y) = u32::try_from(cur) else {
                break;
            };
            let (line, wrapped, cont) = self.extract_visible_row(
                |x| Point::Screen(PointCoordinate { x, y: row_y }),
                0,
                cols.saturating_sub(1),
            )?;
            if !wrapped {
                break;
            }
            let saw_delim = line.chars().any(links::is_url_delimiter);
            total_bytes += line.len();
            parts.push(line);
            steps += 1;
            if !cont || saw_delim {
                break;
            }
        }
        if parts.is_empty() {
            return Ok((None, truncated));
        }
        parts.reverse();
        Ok((Some(parts.concat()), truncated))
    }

    fn extract_wrap_suffix_below(
        &self,
        viewport_bottom: u64,
        total_rows: u64,
        cols: u16,
    ) -> Result<(Option<String>, bool)> {
        let mut parts: Vec<String> = Vec::new();
        let mut cur = viewport_bottom;
        let mut steps = 0usize;
        let mut total_bytes = 0usize;
        let mut truncated = false;
        while cur < total_rows {
            if steps >= MAX_WRAP_EXTRA_ROWS || total_bytes >= MAX_WRAP_EXTRA_BYTES {
                truncated = true;
                break;
            }
            let Ok(row_y) = u32::try_from(cur) else {
                break;
            };
            let (line, wrapped, cont) = self.extract_visible_row(
                |x| Point::Screen(PointCoordinate { x, y: row_y }),
                0,
                cols.saturating_sub(1),
            )?;
            if !cont {
                break;
            }
            let saw_delim = line.chars().any(links::is_url_delimiter);
            total_bytes += line.len();
            parts.push(line);
            steps += 1;
            cur += 1;
            if !wrapped || saw_delim {
                break;
            }
        }
        if parts.is_empty() {
            return Ok((None, truncated));
        }
        Ok((Some(parts.concat()), truncated))
    }

    pub fn take_selection_changed_by_search(&mut self) -> bool {
        std::mem::take(&mut self.selection_changed_by_search)
    }

    pub fn has_selection(&self) -> bool {
        let Some((ref a, ref b)) = self.selection_range else {
            return false;
        };
        let Ok(current) = self.term.active_screen() else {
            return false;
        };
        if self.selection_screen != Some(current) {
            return false;
        }
        matches!(a.point(PointSpace::Screen), Ok(Some(_)))
            && matches!(b.point(PointSpace::Screen), Ok(Some(_)))
    }

    fn mark(&self, rows: &mut [FrameRow]) -> Result<()> {
        let Some(search) = &self.search else {
            return Ok(());
        };
        if search.matches.is_empty() {
            return Ok(());
        }
        let top = self.term.scrollbar()?.offset;
        for (y, row) in rows.iter_mut().enumerate() {
            let Ok(screen_row) = u32::try_from(top + y as u64) else {
                break;
            };
            let on_row = search.on_row(screen_row);
            if on_row.is_empty() {
                continue;
            }
            let starts = starts(row.cells.iter().map(|cell| {
                if cell.spacer {
                    0
                } else {
                    cell.text.chars().count().max(1) as u32
                }
            }));
            for i in on_row {
                let m = search.matches[i];
                let x0 = usize::from(cell_at(&starts, m.start));
                let mut x1 = usize::from(cell_at(&starts, m.end.saturating_sub(1).max(m.start)));
                if row.cells.get(x1).is_some_and(|c| c.wide) {
                    x1 += 1;
                }
                let mark = if search.current == Some(i) {
                    CellMark::Current
                } else {
                    CellMark::Match
                };
                for cell in row.cells.iter_mut().take(x1 + 1).skip(x0) {
                    cell.mark = mark;
                }
            }
        }
        Ok(())
    }

    pub fn find(&mut self, query: &str) -> Result<()> {
        let search = self.search.get_or_insert_with(Search::new);
        search.set_needle(query);
        self.has_manual_selection = false;
        let screen = self.term.active_screen().ok();
        match search.rescan(&self.term, true)? {
            RescanSelection::Selected(a, b) => {
                self.selection_range = Some((a, b));
                self.selection_screen = screen;
            }
            RescanSelection::Cleared => {
                self.selection_range = None;
                self.selection_screen = None;
            }
            RescanSelection::Unchanged if search.current.is_none() => {
                self.selection_range = None;
                self.selection_screen = None;
            }
            RescanSelection::Unchanged => {}
        }
        if let Some(i) = search.current
            && let Some(r) = search.go_to(&mut self.term, i)?
        {
            self.selection_range = Some(r);
            self.selection_screen = self.term.active_screen().ok();
        }
        Ok(())
    }

    pub fn find_step(&mut self, older: bool) -> Result<()> {
        if let Some(search) = &mut self.search {
            self.has_manual_selection = false;
            if let Some(r) = search.step(&mut self.term, older)? {
                self.selection_range = Some(r);
                self.selection_screen = self.term.active_screen().ok();
            } else if search.matches.is_empty() {
                self.selection_range = None;
                self.selection_screen = None;
            }
        }
        Ok(())
    }

    pub fn find_clear(&mut self) {
        self.search = None;
    }

    pub fn found(&self) -> Option<(usize, usize)> {
        let search = self.search.as_ref().filter(|s| !s.is_empty())?;
        Some((search.current.map_or(0, |i| i + 1), search.matches.len()))
    }

    pub fn encode_key(
        &mut self,
        key_code: key::Key,
        mods: key::Mods,
        text: Option<&str>,
    ) -> Result<Vec<u8>> {
        let mut event = key::Event::new()?;
        event
            .set_key(key_code)
            .set_mods(mods)
            .set_action(key::Action::Press)
            .set_utf8(text);
        let mut bytes = Vec::new();
        self.key_encoder
            .set_options_from_terminal(&self.term)
            .encode_to_vec(&event, &mut bytes)?;
        Ok(bytes)
    }

    pub fn key(
        &mut self,
        key_code: key::Key,
        mods: key::Mods,
        text: Option<&str>,
    ) -> Result<()> {
        let bytes = self.encode_key(key_code, mods, text)?;
        self.write(bytes)
    }

    pub fn text(&mut self, text: &str, is_paste: bool) -> Result<()> {
        if is_paste {
            let mut bytes = text.as_bytes().to_vec();
            let mut buf = vec![0u8; bytes.len() + 16];
            let bracketed = self.term.mode(VtMode::BRACKETED_PASTE)?;
            let n = paste::encode(&mut bytes, bracketed, &mut buf)?;
            buf.truncate(n);
            self.write(buf)
        } else {
            self.write(text.as_bytes().to_vec())
        }
    }

    pub fn is_mouse_tracking(&self) -> bool {
        self.term.is_mouse_tracking().unwrap_or(false)
    }

    pub fn encode_mouse(
        &mut self,
        action: mouse::Action,
        button: Option<mouse::Button>,
        mods: key::Mods,
        pos: mouse::Position,
        geom: MouseGeometry,
        any_button_pressed: bool,
    ) -> Result<Vec<u8>> {
        let mut event = mouse::Event::new()?;
        event
            .set_action(action)
            .set_button(button)
            .set_mods(mods)
            .set_position(pos);
        let mut bytes = Vec::new();
        self.mouse_encoder
            .set_options_from_terminal(&self.term)
            .set_size(mouse::EncoderSize {
                screen_width: geom.screen_width.max(1),
                screen_height: geom.screen_height.max(1),
                cell_width: geom.cell_width.max(1),
                cell_height: geom.cell_height.max(1),
                padding_top: geom.pad_px,
                padding_bottom: geom.pad_px,
                padding_left: geom.pad_px,
                padding_right: geom.pad_px,
            })
            .set_any_button_pressed(any_button_pressed)
            .set_track_last_cell(true)
            .encode_to_vec(&event, &mut bytes)?;
        Ok(bytes)
    }

    pub fn send_mouse(
        &mut self,
        action: mouse::Action,
        button: Option<mouse::Button>,
        mods: key::Mods,
        pos: mouse::Position,
        geom: MouseGeometry,
        any_button_pressed: bool,
    ) -> Result<bool> {
        if !self.is_mouse_tracking() {
            return Ok(false);
        }
        let bytes = self.encode_mouse(action, button, mods, pos, geom, any_button_pressed)?;
        if bytes.is_empty() {
            return Ok(false);
        }
        self.write_raw(bytes)?;
        Ok(true)
    }

    /// Handles vertical scroll (`delta_lines < 0` scrolls up / older; `> 0` scrolls down / newer).
    pub fn scroll_wheel(
        &mut self,
        delta_lines: isize,
        mods: key::Mods,
        pos: mouse::Position,
        geom: MouseGeometry,
    ) -> Result<bool> {
        if delta_lines == 0 {
            return Ok(false);
        }
        if self.is_mouse_tracking() && !mods.contains(key::Mods::SHIFT) {
            let button = if delta_lines < 0 {
                mouse::Button::Four
            } else {
                mouse::Button::Five
            };
            let steps = delta_lines.unsigned_abs().min(12);
            let mut sent = false;
            for _ in 0..steps {
                let bytes =
                    self.encode_mouse(mouse::Action::Press, Some(button), mods, pos, geom, false)?;
                if !bytes.is_empty() {
                    self.write_raw(bytes)?;
                    sent = true;
                }
            }
            return Ok(sent);
        }

        let alt_screen = self
            .term
            .active_screen()
            .is_ok_and(|s| s == Screen::Alternate);
        if alt_screen
            && !mods.contains(key::Mods::SHIFT)
            && self.term.mode(VtMode::ALT_SCROLL).unwrap_or(false)
        {
            let arrow = if delta_lines < 0 {
                key::Key::ArrowUp
            } else {
                key::Key::ArrowDown
            };
            let steps = delta_lines.unsigned_abs().min(12);
            for _ in 0..steps {
                let bytes = self.encode_key(arrow, key::Mods::empty(), None)?;
                self.write_raw(bytes)?;
            }
            return Ok(true);
        }

        self.term
            .scroll_viewport(ScrollViewport::Delta(delta_lines));
        Ok(true)
    }

    /// Viewport-only scrollback adjustment (NEVER emits mouse wheel or ALT_SCROLL arrow keys).
    pub fn scroll(&mut self, delta_lines: isize) {
        self.term
            .scroll_viewport(ScrollViewport::Delta(delta_lines));
    }

    pub fn focus(&mut self, focused: bool) -> Result<()> {
        if self.term.mode(VtMode::FOCUS_EVENT)?
            && let Some(process) = &self.process
        {
            let mut bytes = [0u8; 3];
            let event = if focused {
                focus::Event::Gained
            } else {
                focus::Event::Lost
            };
            let n = event.encode(&mut bytes)?;
            process.write_user(bytes[..n].to_vec());
        }
        Ok(())
    }

    pub fn select(&mut self, x: u16, y: u16, start: bool, clicks: u32) -> Result<()> {
        let point = Point::Viewport(PointCoordinate {
            x: x.min(self.size.cols.saturating_sub(1)),
            y: u32::from(y.min(self.size.rows.saturating_sub(1))),
        });
        if start {
            self.term.set_selection(None)?;
            self.selection_range = None;
            self.selection_screen = None;
            self.anchor = Some(self.term.track_grid_ref(point)?);
        }
        let end = self.term.grid_ref(point)?;
        let selection = if clicks >= 3 {
            self.term.select_line(SelectLineOptions::new(end))?
        } else if clicks == 2 {
            self.term.select_word(SelectWordOptions::new(end))?
        } else {
            self.anchor
                .as_ref()
                .map(|anchor| anchor.snapshot(&self.term))
                .transpose()?
                .flatten()
                .map(|anchor_start| Selection::new(anchor_start, end, false))
        };
        let tracked = if let Some(ref sel) = selection {
            self.term.set_selection(Some(sel))?;
            track_selection_bounds(&self.term, sel)?
        } else {
            self.term.set_selection(None)?;
            None
        };
        self.has_manual_selection = tracked.is_some();
        self.selection_screen = tracked
            .as_ref()
            .and_then(|_| self.term.active_screen().ok());
        self.selection_range = tracked;
        Ok(())
    }

    pub fn clear_selection(&mut self) -> Result<()> {
        self.term.set_selection(None)?;
        self.anchor = None;
        self.selection_range = None;
        self.selection_screen = None;
        self.has_manual_selection = false;
        Ok(())
    }

    pub fn select_all(&mut self) -> Result<()> {
        let sel = self.term.select_all()?;
        let tracked = if let Some(ref s) = sel {
            self.term.set_selection(Some(s))?;
            track_selection_bounds(&self.term, s)?
        } else {
            None
        };
        if tracked.is_some() {
            self.selection_range = tracked;
            self.selection_screen = self.term.active_screen().ok();
            self.has_manual_selection = true;
        } else {
            self.clear_selection()?;
        }
        Ok(())
    }

    /// Copies active selection with SGR-8 `invisible` cells strictly redacted so hidden text
    /// never leaks into clipboard, `PanelContext`, or Agent pills.
    pub fn copy_selection(&self) -> Result<String> {
        self.copy_selection_bounded(MAX_COPY_BYTES)
    }

    /// Copies up to `max_bytes` of the active selection (used by `context_excerpt` so even
    /// `Cmd+A` on a 10 MiB scrollback stops after 16 KiB instead of walking megabytes).
    pub fn copy_selection_bounded(&self, max_bytes: usize) -> Result<String> {
        let Some((ref a, ref b)) = self.selection_range else {
            return Ok(String::new());
        };
        let Ok(current_screen) = self.term.active_screen() else {
            return Ok(String::new());
        };
        if self.selection_screen != Some(current_screen) {
            return Ok(String::new());
        }
        let (Some(p0), Some(p1)) = (a.point(PointSpace::Screen)?, b.point(PointSpace::Screen)?)
        else {
            return Ok(String::new());
        };
        let cols = self.term.cols()?;
        let total = self.term.total_rows()?;
        if cols == 0 || total == 0 {
            return Ok(String::new());
        }
        let (start, end) = if (p0.y, p0.x) <= (p1.y, p1.x) {
            (p0, p1)
        } else {
            (p1, p0)
        };
        let max_y = (total - 1) as u32;
        let y0 = start.y.min(max_y);
        let y1 = end.y.min(max_y);
        let cap = max_bytes.min(MAX_COPY_BYTES);

        let mut logical_lines: Vec<String> = Vec::new();
        let mut current_line = String::new();
        let mut total_bytes = 0usize;

        for y in y0..=y1 {
            let x0 = if y == y0 {
                start.x.min(cols - 1)
            } else {
                0
            };
            let x1 = if y == y1 {
                end.x.min(cols - 1)
            } else {
                cols - 1
            };
            let (row_text, wrapped, cont) = self.extract_visible_row(
                |x| Point::Screen(PointCoordinate { x, y }),
                x0,
                x1,
            )?;
            if y > y0 && !cont {
                let trimmed = current_line.trim_end_matches(' ').to_string();
                total_bytes += trimmed.len() + 1;
                logical_lines.push(trimmed);
                current_line.clear();
            }
            current_line.push_str(&row_text);
            if !wrapped && y == y1 {
                // Trimmed below.
            }
            if total_bytes + current_line.len() >= cap {
                break;
            }
        }
        logical_lines.push(current_line.trim_end_matches(' ').to_string());
        let mut out = logical_lines.join("\n");
        if out.len() > cap {
            let mut end_idx = cap;
            while end_idx > 0 && !out.is_char_boundary(end_idx) {
                end_idx -= 1;
            }
            out.truncate(end_idx);
        }
        Ok(out)
    }

    pub fn link_at(&self, viewport_x: u16, viewport_y: u16) -> Result<Option<HoveredLink>> {
        links::link_at(&self.term, viewport_x, viewport_y)
    }

    /// Reads visible characters from one physical row range `x0..=x1`, redacting SGR-8 `invisible`
    /// cells to spaces and skipping wide-character spacers.
    fn extract_visible_row(
        &self,
        make_point: impl Fn(u16) -> Point,
        x0: u16,
        x1: u16,
    ) -> Result<(String, bool, bool)> {
        let mut out = String::with_capacity(usize::from(x1.saturating_sub(x0)) + 1);
        let mut buf = [char::default(); 32];
        let mut wrapped = false;
        let mut wrap_cont = false;

        for x in x0..=x1 {
            let g = self.term.grid_ref(make_point(x))?;
            if x == x0 {
                let row = g.row()?;
                wrapped = row.is_wrapped().unwrap_or(false);
                wrap_cont = row.is_wrap_continuation().unwrap_or(false);
            }
            let cell = g.cell()?;
            let wide = cell.wide()?;
            if matches!(wide, CellWide::SpacerHead | CellWide::SpacerTail) {
                continue;
            }
            // Fast path: skip style FFI lookup on unstyled cells; redact SGR-8 invisible cells!
            let invisible = cell.has_styling().unwrap_or(false)
                && g.style().map(|s| s.invisible).unwrap_or(false);
            if invisible || !cell.has_text().unwrap_or(false) {
                out.push(' ');
                continue;
            }
            match g.graphemes(&mut buf) {
                Ok(n) if n > 0 => {
                    for &ch in &buf[..n] {
                        out.push(ch);
                    }
                }
                Ok(_) => out.push(' '),
                Err(VtError::OutOfSpace { required }) => {
                    let mut dyn_buf = vec![char::default(); required];
                    let n = g.graphemes(&mut dyn_buf)?;
                    for &ch in &dyn_buf[..n] {
                        out.push(ch);
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok((out, wrapped, wrap_cont))
    }

    /// Reads bounded clean plain-text output for `terminal.read` agent calls in O(tail_lines)
    /// time with SGR-8 invisible cells strictly redacted:
    /// - `screen_only == true`: reads the EXACT visible viewport (`Point::Viewport(0..rows)`).
    /// - `screen_only == false`: walks backwards from the newest screen row stopping as soon as
    ///   `tail_lines` logical lines (or `max_bytes`) are collected (never formats full 10 MiB!).
    pub fn read_output(
        &mut self,
        tail_lines: usize,
        max_bytes: usize,
        screen_only: bool,
    ) -> Result<TerminalReadOutput> {
        let tail_lines = tail_lines.clamp(1, 1000);
        let max_bytes = max_bytes.clamp(256, MAX_READ_BYTES);
        let total_rows = self.term.total_rows()?;
        let cols = self.term.cols()?;
        let vp_rows = self.term.rows()?;
        let password_input = self.is_password_input();

        if cols == 0 || total_rows == 0 || vp_rows == 0 {
            return Ok(TerminalReadOutput {
                total_rows,
                returned_rows: 0,
                truncated: false,
                password_input,
                text: String::new(),
            });
        }

        let mut logical_lines: Vec<String> = Vec::new();
        let mut truncated = false;

        if screen_only {
            // Exact visible viewport (even when scrolled up into scrollback!).
            let mut current = String::new();
            for y in 0..vp_rows {
                let (row_text, _wrapped, cont) = self.extract_visible_row(
                    |x| Point::Viewport(PointCoordinate { x, y: u32::from(y) }),
                    0,
                    cols - 1,
                )?;
                if y > 0 && !cont {
                    logical_lines.push(current.trim_end_matches(' ').to_string());
                    current.clear();
                }
                current.push_str(&row_text);
            }
            logical_lines.push(current.trim_end_matches(' ').to_string());
            // Drop trailing completely empty viewport lines so idle screens stay compact.
            while logical_lines.len() > 1 && logical_lines.last().is_some_and(String::is_empty) {
                logical_lines.pop();
            }
            if logical_lines.len() > tail_lines {
                truncated = true;
                let keep_from = logical_lines.len() - tail_lines;
                logical_lines.drain(0..keep_from);
            }
        } else {
            // Walk backwards from bottom of screen with STRICT per-physical-row & byte caps
            // so even a single multi-megabyte soft-wrapped line without LF completes in <1ms!
            const MAX_TAIL_PHYSICAL_ROWS: usize = 2_500;
            let mut rev_lines: Vec<String> = Vec::new();
            let mut acc_segments: Vec<String> = Vec::new();
            let mut acc_bytes = 0usize;
            let mut collected_bytes = 0usize;
            let mut scanned_rows = 0usize;
            let byte_stop = max_bytes.saturating_add(4096);
            let mut y = total_rows;
            let mut skipped_trailing_blanks = true;

            while y > 0 {
                y -= 1;
                scanned_rows += 1;
                let Ok(row_y) = u32::try_from(y) else {
                    break;
                };
                let (row_text, _wrapped, cont) = self.extract_visible_row(
                    |x| Point::Screen(PointCoordinate { x, y: row_y }),
                    0,
                    cols - 1,
                )?;
                acc_bytes += row_text.len();
                acc_segments.push(row_text);
                if !cont {
                    acc_segments.reverse();
                    let full_line = acc_segments.concat();
                    acc_segments.clear();
                    acc_bytes = 0;
                    let trimmed = full_line.trim_end_matches(' ').to_string();
                    if skipped_trailing_blanks && trimmed.is_empty() && y > 0 {
                        if scanned_rows >= MAX_TAIL_PHYSICAL_ROWS {
                            truncated = true;
                            break;
                        }
                        continue;
                    }
                    skipped_trailing_blanks = false;
                    collected_bytes += trimmed.len() + 1;
                    rev_lines.push(trimmed);
                    if rev_lines.len() >= tail_lines
                        || collected_bytes >= byte_stop
                        || scanned_rows >= MAX_TAIL_PHYSICAL_ROWS
                    {
                        if y > 0 {
                            truncated = true;
                        }
                        break;
                    }
                } else if collected_bytes + acc_bytes >= byte_stop
                    || scanned_rows >= MAX_TAIL_PHYSICAL_ROWS
                {
                    // Mid-line cap on giant soft-wrapped lines (e.g. minified JS / 1-line JSON).
                    if y > 0 {
                        truncated = true;
                    }
                    break;
                }
            }
            if !acc_segments.is_empty() {
                acc_segments.reverse();
                let trimmed = acc_segments.concat().trim_end_matches(' ').to_string();
                rev_lines.push(trimmed);
            }
            rev_lines.reverse();
            logical_lines = rev_lines;
        }

        let mut selected = logical_lines.join("\n");
        if selected.len() > max_bytes {
            truncated = true;
            let mut byte_start = selected.len() - max_bytes;
            while byte_start < selected.len() && !selected.is_char_boundary(byte_start) {
                byte_start += 1;
            }
            selected = selected[byte_start..].to_string();
        }

        let returned_rows = if selected.is_empty() {
            0
        } else {
            selected.split('\n').count()
        };

        Ok(TerminalReadOutput {
            total_rows,
            returned_rows,
            truncated,
            password_input,
            text: selected,
        })
    }

    /// Extracts a bounded SGR-8-redacted excerpt for `PanelContext` (`Cmd+I` / `Shift+Cmd+I` / `Shift+Cmd+A`).
    pub fn context_excerpt(&mut self, max_bytes: usize) -> Result<TerminalContextExcerpt> {
        let cap = max_bytes.clamp(256, MAX_CONTEXT_EXCERPT_BYTES);
        let password_input = self.is_password_input();

        let selection = self
            .copy_selection_bounded(cap.saturating_add(1))
            .unwrap_or_default();
        if !selection.trim().is_empty() {
            let mut text = selection;
            let mut truncated = false;
            if text.len() > cap {
                truncated = true;
                let mut end = cap;
                while end > 0 && !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
            }
            return Ok(TerminalContextExcerpt {
                is_selection: true,
                truncated,
                password_input,
                text,
            });
        }

        let out = self.read_output(120, cap, false)?;
        Ok(TerminalContextExcerpt {
            is_selection: false,
            truncated: out.truncated,
            password_input: out.password_input,
            text: out.text,
        })
    }

    fn write(&mut self, bytes: Vec<u8>) -> Result<()> {
        if self.done || bytes.is_empty() {
            return Ok(());
        }
        self.clear_selection()?;
        self.term.scroll_viewport(ScrollViewport::Bottom);
        self.write_raw(bytes)
    }

    fn write_raw(&mut self, bytes: Vec<u8>) -> Result<()> {
        if self.done || bytes.is_empty() {
            return Ok(());
        }
        if let Some(process) = &self.process {
            if !process.write_user(bytes) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "terminal input buffer full (stdin blocked)",
                )
                .into());
            }
        } else if self.demo {
            self.demo_input(&bytes);
            self.output_seq = self.output_seq.wrapping_add(1);
            self.touched();
        }
        Ok(())
    }

    fn demo_input(&mut self, bytes: &[u8]) {
        for ch in String::from_utf8_lossy(bytes).chars() {
            match ch {
                '\r' | '\n' => {
                    self.term.vt_write(b"\r\n");
                    let line = std::mem::take(&mut self.demo_line);
                    let line = line.trim();
                    if line == "exit" {
                        self.done = true;
                        self.state = "exited (0)".into();
                        return;
                    } else if line == "clear" {
                        self.term.vt_write(b"\x1b[H\x1b[2J");
                    } else if line == "stty size" {
                        self.term.vt_write(
                            format!("{} {}\r\n", self.size.rows, self.size.cols).as_bytes(),
                        );
                    } else if let Some(text) = line.strip_prefix("echo ") {
                        self.term.vt_write(format!("{text}\r\n").as_bytes());
                    } else if !line.is_empty() {
                        self.term
                            .vt_write(b"demo: try echo, clear, stty size, or exit\r\n");
                    }
                    self.term.vt_write(b"\x1b[32m$\x1b[0m ");
                }
                '\x03' => {
                    self.demo_line.clear();
                    self.term.vt_write(b"^C\r\n\x1b[32m$\x1b[0m ");
                }
                '\x7f' | '\x08' => {
                    if self.demo_line.pop().is_some() {
                        self.term.vt_write(b"\x08 \x08");
                    }
                }
                c if !c.is_control() => {
                    self.demo_line.push(c);
                    self.term.vt_write(c.encode_utf8(&mut [0; 4]).as_bytes());
                }
                _ => {}
            }
        }
    }
}

fn track_selection_bounds(
    term: &Terminal<'_, '_>,
    sel: &Selection<'_>,
) -> Result<Option<(TrackedGridRef, TrackedGridRef)>> {
    let s = term.point_from_grid_ref(&sel.start(), PointSpace::Screen)?;
    let e = term.point_from_grid_ref(&sel.end(), PointSpace::Screen)?;
    if let (Some(sc), Some(ec)) = (s, e) {
        Ok(Some((
            term.track_grid_ref(Point::Screen(sc))?,
            term.track_grid_ref(Point::Screen(ec))?,
        )))
    } else {
        Ok(None)
    }
}

fn parse_osc7_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path_str = if let Some(rest) = trimmed.strip_prefix("file://") {
        let slash = rest.find('/')?;
        percent_decode(&rest[slash..])
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        return None;
    };
    let path = PathBuf::from(path_str);
    path.is_dir().then_some(path)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Stream-aware byte state machine persisting across `vt_write` chunks to detect `ESC c`
/// (RIS reset) or any DEC private mode set/reset (`ESC [ ? <params> h/l`, including combined
/// modes like `ESC[?25;1049h` and sequences split across arbitrary chunk boundaries).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EscWatch {
    Ground,
    Esc,
    CsiStart,
    CsiPrivate,
}

impl EscWatch {
    fn scan(&mut self, bytes: &[u8]) -> bool {
        let mut triggered = false;
        for &b in bytes {
            *self = match (*self, b) {
                (_, 0x1b) => Self::Esc,
                (Self::Esc, b'c') => {
                    triggered = true;
                    Self::Ground
                }
                (Self::Esc, b'[') => Self::CsiStart,
                (Self::CsiStart, b'?') => Self::CsiPrivate,
                (Self::CsiPrivate, b'0'..=b'9' | b';') => Self::CsiPrivate,
                (Self::CsiPrivate, b'h' | b'l') => {
                    triggered = true;
                    Self::Ground
                }
                _ => Self::Ground,
            };
        }
        triggered
    }
}

fn hash_row(cells: &[FrameCell]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, byte: u8| {
        *h ^= u64::from(byte);
        *h = h.wrapping_mul(0x100000001b3);
    };
    for c in cells {
        for &b in c.text.as_bytes() {
            mix(&mut h, b);
        }
        mix(&mut h, 0xFF);
        mix(&mut h, c.fg.r);
        mix(&mut h, c.fg.g);
        mix(&mut h, c.fg.b);
        mix(&mut h, c.bg.r);
        mix(&mut h, c.bg.g);
        mix(&mut h, c.bg.b);
        let flags = u8::from(c.has_explicit_bg)
            | (u8::from(c.bold) << 1)
            | (u8::from(c.italic) << 2)
            | (u8::from(c.faint) << 3)
            | (u8::from(c.invisible) << 4)
            | (u8::from(c.strikethrough) << 5)
            | (u8::from(c.wide) << 6)
            | (u8::from(c.selected) << 7);
        mix(&mut h, flags);
        mix(&mut h, c.underline as u8);
        mix(&mut h, c.mark as u8);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn noop_wake() -> WakeCallback {
        Arc::new(|| {})
    }

    #[test]
    fn light_theme_defaults_and_color_scheme_report_light() {
        let mut engine = TerminalEngine::empty(80, 24, noop_wake()).unwrap();
        let replies: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let replies_ref = Arc::clone(&replies);
        engine
            .term
            .on_pty_write(move |_, bytes| {
                replies_ref.lock().unwrap().extend_from_slice(bytes);
            })
            .unwrap();

        let frame = engine.frame().unwrap();
        assert_eq!(frame.background, LIGHT_BG_FOCUSED);
        assert_eq!(frame.foreground, LIGHT_FG);

        // DEC 2031 color scheme query (`CSI ? 996 n`) must report Light (`CSI ? 997 ; 2 n`).
        engine.term.vt_write(b"\x1b[?996n");
        let reply = String::from_utf8(replies.lock().unwrap().clone()).unwrap();
        assert_eq!(reply, "\x1b[?997;2n");
    }

    #[test]
    fn parses_colors_wide_graphemes_alt_screen_and_reflows() {
        let mut engine = TerminalEngine::empty(12, 4, noop_wake()).unwrap();
        engine
            .term
            .vt_write("\x1b[31mA\x1b[0m漢e\u{0301}1234567890".as_bytes());
        let frame = engine.frame().unwrap();
        assert_eq!(frame.rows_data[0].cells[0].text, "A");
        assert_eq!(
            frame.rows_data[0].cells[0].fg,
            RgbColor {
                r: 196,
                g: 43,
                b: 28,
            }
        );
        assert_eq!(frame.rows_data[0].cells[1].text, "漢");
        assert!(frame.rows_data[0].cells[1].wide);
        assert!(frame.rows_data[0].cells[2].spacer);
        assert_eq!(frame.rows_data[0].cells[3].text, "e\u{0301}");

        engine.resize(24, 4, 8, 18).unwrap();
        let out = engine.read_output(20, 4096, false).unwrap();
        assert!(out.text.contains("A漢e\u{0301}1234567890"));

        engine.term.vt_write(b"\x1b[?1049h\x1b[HALT");
        let alt = engine.frame().unwrap();
        assert!(alt.alt_screen);
        assert_eq!(alt.rows_data[0].cells[0].text, "A");
        engine.term.vt_write(b"\x1b[?1049l");
        assert!(!engine.frame().unwrap().alt_screen);
    }

    #[test]
    fn encodes_cursor_keys_ctrl_c_and_sgr_mouse_events() {
        let mut engine = TerminalEngine::empty(80, 24, noop_wake()).unwrap();
        assert_eq!(
            engine
                .encode_key(key::Key::ArrowUp, key::Mods::empty(), None)
                .unwrap(),
            b"\x1b[A"
        );
        engine.term.vt_write(b"\x1b[?1h");
        assert_eq!(
            engine
                .encode_key(key::Key::ArrowUp, key::Mods::empty(), None)
                .unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            engine
                .encode_key(key::Key::C, key::Mods::CTRL, Some("c"))
                .unwrap(),
            b"\x03"
        );

        engine.term.vt_write(b"\x1b[?1000h\x1b[?1006h");
        assert!(engine.is_mouse_tracking());
        let geom = MouseGeometry {
            screen_width: 640,
            screen_height: 432,
            cell_width: 8,
            cell_height: 18,
            pad_px: 0,
        };
        let encoded = engine
            .encode_mouse(
                mouse::Action::Press,
                Some(mouse::Button::Left),
                key::Mods::empty(),
                mouse::Position { x: 18.0, y: 38.0 },
                geom,
                true,
            )
            .unwrap();
        assert_eq!(encoded, b"\x1b[<0;3;3M");
    }

    #[test]
    fn bracketed_paste_and_selection_copy_and_find_anchor() {
        let mut engine = TerminalEngine::empty(40, 6, noop_wake()).unwrap();
        engine.term.vt_write(b"alpha beta\r\ngamma BETA\r\n");

        engine.select(0, 0, true, 1).unwrap();
        engine.select(4, 0, false, 1).unwrap();
        assert_eq!(engine.copy_selection().unwrap(), "alpha");

        engine.find("beta").unwrap();
        assert_eq!(engine.found(), Some((2, 2)));
        engine.find_step(true).unwrap();
        assert_eq!(engine.found(), Some((1, 2)));

        let excerpt = engine.context_excerpt(4096).unwrap();
        assert!(excerpt.is_selection);
        assert_eq!(excerpt.text, "beta");

        engine.find_clear();
        assert_eq!(engine.found(), None);
    }

    #[test]
    fn sgr8_invisible_text_is_redacted_from_read_copy_and_context() {
        let mut engine = TerminalEngine::empty(60, 6, noop_wake()).unwrap();
        engine
            .term
            .vt_write(b"public \x1b[8mTOP_SECRET_TOKEN\x1b[0m visible\r\n");
        let read = engine.read_output(20, 4096, false).unwrap();
        assert!(read.text.contains("public"));
        assert!(read.text.contains("visible"));
        assert!(
            !read.text.contains("TOP_SECRET_TOKEN"),
            "SGR 8 concealed text must NEVER leak via terminal.read; got: {:?}",
            read.text
        );

        engine.select_all().unwrap();
        let copied = engine.copy_selection().unwrap();
        assert!(
            !copied.contains("TOP_SECRET_TOKEN"),
            "SGR 8 concealed text must NEVER leak via copy_selection; got: {:?}",
            copied
        );
        let excerpt = engine.context_excerpt(4096).unwrap();
        assert!(
            !excerpt.text.contains("TOP_SECRET_TOKEN"),
            "SGR 8 concealed text must NEVER leak via context_excerpt; got: {:?}",
            excerpt.text
        );
    }

    #[test]
    fn screen_only_reads_exact_scrolled_viewport() {
        let mut engine = TerminalEngine::empty(40, 4, noop_wake()).unwrap();
        for i in 0..30 {
            engine.term.vt_write(format!("row-{i:02}\r\n").as_bytes());
        }
        // Scroll up 15 lines into scrollback history.
        engine.scroll(-15);
        let vp = engine.read_output(50, 4096, true).unwrap();
        assert!(
            !vp.text.contains("row-29"),
            "screen_only when scrolled up must return visible viewport, not latest bottom rows: {:?}",
            vp.text
        );
        assert!(
            vp.returned_rows <= 4,
            "screen_only must return at most viewport rows (4), got {}",
            vp.returned_rows
        );
    }

    #[test]
    fn resolves_osc8_and_wrapped_plain_urls_safely_in_frame() {
        let mut engine = TerminalEngine::empty(20, 6, noop_wake()).unwrap();
        engine
            .term
            .vt_write(b"\x1b]8;;https://superapp.dev/docs\x1b\\Docs\x1b]8;;\x1b\\ ");
        engine
            .term
            .vt_write(b"\x1b]8;;file:///etc/passwd\x1b\\Bad\x1b]8;;\x1b\\\r\n");
        engine
            .term
            .vt_write(b"Visit https://example.com/very/long/path/segment ok\r\n");

        let frame = engine.frame().unwrap();
        let osc8 = links::link_at_in_frame(&frame, 1, 0).expect("allowed OSC 8 link");
        assert!(osc8.is_osc8);
        assert_eq!(osc8.url, "https://superapp.dev/docs");
        assert!(links::link_at_in_frame(&frame, 6, 0).is_none());

        let wrapped = links::link_at_in_frame(&frame, 2, 2).expect("wrapped plain URL on row 2");
        assert!(!wrapped.is_osc8);
        assert_eq!(wrapped.url, "https://example.com/very/long/path/segment");
        assert!(wrapped.spans.len() >= 2);
    }

    #[test]
    fn scrollback_retains_thousands_of_lines_within_byte_budget() {
        let mut engine = TerminalEngine::empty(80, 24, noop_wake()).unwrap();
        for i in 0..4500 {
            engine
                .term
                .vt_write(format!("scrollback-line-{i:05}\r\n").as_bytes());
        }
        assert!(engine.term.total_rows().unwrap() >= 4500);
        let tail = engine.read_output(10, 4096, false).unwrap();
        assert!(tail.truncated);
        assert!(tail.text.contains("scrollback-line-04499"));
    }

    #[test]
    fn giant_single_soft_wrapped_line_reads_tail_bounded_fast() {
        let mut engine = TerminalEngine::empty(80, 24, noop_wake()).unwrap();
        // 320 KiB single line with zero newlines (~4000 soft-wrapped rows!).
        let chunk = "abcdefghij".repeat(80);
        for _ in 0..400 {
            engine.term.vt_write(chunk.as_bytes());
        }
        engine.term.vt_write(b"END_MARKER_TAIL");
        let t0 = std::time::Instant::now();
        let out = engine.read_output(120, MAX_CONTEXT_EXCERPT_BYTES, false).unwrap();
        assert!(out.truncated);
        assert!(out.text.len() <= MAX_CONTEXT_EXCERPT_BYTES);
        assert!(out.text.ends_with("END_MARKER_TAIL"));
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(500),
            "reading giant soft-wrapped line took too long: {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn demo_shell_executes_echo_stty_clear_and_exit() {
        let mut engine = TerminalEngine::new(EngineMode::Demo, 80, 24, None, noop_wake()).unwrap();
        engine.text("echo hi_demo\r", false).unwrap();
        assert!(engine.read_output(50, 4096, false).unwrap().text.contains("hi_demo"));
        engine.text("stty size\r", false).unwrap();
        assert!(engine.read_output(50, 4096, false).unwrap().text.contains("24 80"));
        engine.text("exit\r", false).unwrap();
        assert!(engine.finished());
        assert_eq!(engine.status(), Some("exited (0)"));
    }

    #[test]
    fn alt_screen_switch_invalidates_selection_and_never_copies_alt_cells() {
        let mut engine = TerminalEngine::empty(80, 24, noop_wake()).unwrap();
        engine.term.vt_write(b"MAIN_SCREEN_LINE\r\n");
        engine.select(0, 0, true, 2).unwrap();
        assert!(engine.has_selection());
        assert_eq!(engine.copy_selection().unwrap().trim(), "MAIN_SCREEN_LINE");

        // Switch into alternate screen and paint unrelated content.
        engine.term.vt_write(b"\x1b[?1049h\x1b[HALT_SCREEN_SECRET");
        assert!(
            !engine.has_selection(),
            "selection from primary screen must not remain valid on alternate screen"
        );
        assert!(
            engine.copy_selection().unwrap().is_empty(),
            "copy_selection must never copy unrelated alternate-screen cells"
        );
        let ex = engine.context_excerpt(4096).unwrap();
        assert!(!ex.is_selection);
        let _ = engine.frame().unwrap();
        assert!(!engine.has_selection());

        // Same-screen RIS (`ESC c`) also clears Ghostty's internal selection.
        engine.term.vt_write(b"\x1b[?1049lMAIN_AGAIN\r\n");
        let _ = engine.frame().unwrap();
        engine.select(0, 0, true, 2).unwrap();
        assert!(engine.vt_selection_live());
        engine.term.vt_write(b"\x1bc");
        assert!(
            !engine.vt_selection_live(),
            "RIS (ESC c) must clear Ghostty's active selection"
        );
    }

    #[test]
    fn same_pass_split_combined_alt_screen_roundtrip_invalidates_selection() {
        let mut engine = TerminalEngine::empty(80, 24, noop_wake()).unwrap();
        engine.feed_vt_bytes(b"PRIMARY_TEXT\r\n");
        engine.select(0, 0, true, 2).unwrap();
        assert!(engine.has_selection());
        assert_eq!(engine.copy_selection().unwrap().trim(), "PRIMARY_TEXT");

        // Split combined DEC private mode enter+leave across 3 chunks returning to Primary screen.
        engine.feed_vt_bytes(b"\x1b[?25;");
        engine.feed_vt_bytes(b"1049hALT_BODY\x1b[?25;");
        engine.feed_vt_bytes(b"1049l");

        assert!(
            !engine.has_selection(),
            "same-pass split combined alt-screen round-trip must invalidate obsolete primary selection"
        );
        assert!(engine.copy_selection().unwrap().is_empty());
    }

    #[test]
    fn find_losing_match_clears_selection_and_flags_search_change() {
        let mut engine = TerminalEngine::empty(40, 6, noop_wake()).unwrap();
        engine.term.vt_write(b"needle_once\r\n");
        engine.find("needle_once").unwrap();
        assert!(engine.has_selection());
        assert_eq!(engine.copy_selection().unwrap(), "needle_once");

        // Clear screen and overwrite so match disappears, then force rescan via frame().
        engine.term.vt_write(b"\x1b[3J\x1b[2J\x1b[Hcompletely_other_text\r\n");
        engine.touched();
        // Reset cooldown by calling find with same query or sleeping past cooldown:
        // Wait: trigger rescan directly via search cooldown expiry.
        std::thread::sleep(std::time::Duration::from_millis(360));
        let _ = engine.frame().unwrap();
        assert!(
            engine.take_selection_changed_by_search(),
            "losing Find match must flag selection_changed_by_search"
        );
        assert!(
            !engine.has_selection(),
            "losing Find match must clear selection_range"
        );
        assert!(engine.copy_selection().unwrap().is_empty());
    }

    #[test]
    fn thousands_of_blank_rows_respect_physical_row_cap() {
        let mut engine = TerminalEngine::empty(80, 24, noop_wake()).unwrap();
        engine.term.vt_write(b"TOP_NONBLANK\r\n");
        let blanks = "\r\n".repeat(4000);
        engine.term.vt_write(blanks.as_bytes());
        let t0 = std::time::Instant::now();
        let out = engine.read_output(120, MAX_CONTEXT_EXCERPT_BYTES, false).unwrap();
        assert!(out.truncated, "4000 trailing blank rows must hit row cap");
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(500),
            "reading 4000 blank rows took too long: {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn truncated_excessively_long_wrapped_url_is_rejected_safely() {
        let mut engine = TerminalEngine::empty(20, 6, noop_wake()).unwrap();
        // Write a URL spanning 25 wrapped rows (exceeds MAX_WRAP_EXTRA_ROWS=16) without spaces.
        let huge = format!("https://example.com/{}", "a".repeat(500));
        engine.term.vt_write(huge.as_bytes());
        engine.term.scroll_viewport(ScrollViewport::Top);
        let frame = engine.frame().unwrap();
        assert!(
            frame.wrap_suffix_truncated,
            "25-row wrapped URL below viewport must mark wrap_suffix_truncated"
        );
        assert!(
            links::link_at_in_frame(&frame, 5, 0).is_none(),
            "incomplete truncated wrapped URL must be rejected rather than opening partial target"
        );
    }

    #[test]
    fn exec_command_validates_controls_alt_screen_exit_and_runs_in_demo_shell() {
        let mut engine = TerminalEngine::new(EngineMode::Demo, 80, 24, None, noop_wake()).unwrap();

        // Rejects empty, oversized, and raw control characters (ESC, CR, NUL, Ctrl+C).
        assert!(engine.exec_command("", true).is_err());
        assert!(engine.exec_command(&"a".repeat(8193), true).is_err());
        assert!(engine.exec_command("echo \x1b[31mhi", true).is_err());
        assert!(engine.exec_command("echo hi\rrm -rf /", true).is_err());
        assert!(engine.exec_command("echo \0hi", true).is_err());
        assert!(engine.exec_command("echo \x03", true).is_err());

        // Blocks injection while a full-screen alternate-screen TUI (`nvim`/`btop`) is active.
        engine.feed_vt_bytes(b"\x1b[?1049h");
        assert!(engine.is_alt_screen());
        let alt_err = engine.exec_command("echo blocked", true).unwrap_err();
        assert!(
            alt_err.contains("alternate screen"),
            "expected alt-screen block error, got: {alt_err}"
        );
        engine.feed_vt_bytes(b"\x1b[?1049l");
        assert!(!engine.is_alt_screen());

        // Succeeds on main screen and advances output_seq.
        let seq0 = engine.output_seq();
        engine.exec_command("echo agent_exec_ok", true).unwrap();
        assert!(engine.output_seq() > seq0);
        let out = engine.read_output(20, 4096, false).unwrap();
        assert!(out.text.contains("agent_exec_ok"), "got: {}", out.text);

        // Once shell exits, subsequent exec_command calls must fail cleanly.
        engine.exec_command("exit", true).unwrap();
        assert!(engine.finished());
        let exit_err = engine.exec_command("echo after_exit", true).unwrap_err();
        assert!(
            exit_err.contains("exited"),
            "expected exited error, got: {exit_err}"
        );
    }
}
