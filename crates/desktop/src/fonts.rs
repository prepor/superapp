//! Embedded open-source terminal fonts (Geist Mono, Noto Sans Symbols 2, Symbols Nerd Font Mono)
//! registered once per GPUI `App` and cached in a GPUI `Global` (zero per-frame CoreText
//! family enumeration, keeping Overview zoom and 120Hz scrolling fast).

use std::borrow::Cow;
use std::sync::Arc;

use gpui::{
    App, Font, FontFallbacks, FontId, FontStyle, FontWeight, Global, TextRun, Window, px, rgb,
};

pub const TERMINAL_FONT_PRIMARY: &str = "Geist Mono";
pub const TERMINAL_FONT_SYMBOLS: &str = "Noto Sans Symbols 2";
pub const TERMINAL_FONT_NERD: &str = "Symbols Nerd Font Mono";
pub const TERMINAL_FONT_SIZE_PX: f32 = 13.0;

static GEIST_MONO_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/GeistMono-Variable.ttf");
static GEIST_MONO_ITALIC: &[u8] =
    include_bytes!("../../../assets/fonts/GeistMono-Italic-Variable.ttf");
static NOTO_SYMBOLS_2: &[u8] =
    include_bytes!("../../../assets/fonts/NotoSansSymbols2-Regular.ttf");
static SYMBOLS_NERD_MONO: &[u8] =
    include_bytes!("../../../assets/fonts/SymbolsNerdFontMono-Regular.ttf");

struct TerminalFontsRegistered;
impl Global for TerminalFontsRegistered {}

/// Registers all 4 bundled terminal fonts into GPUI's in-memory text system once per `App`.
/// Always registers into `memory_source` regardless of whether macOS already has a system
/// `Geist Mono` installed, so `Symbols Nerd Font Mono` and `Noto Sans Symbols 2` are always loaded.
pub fn register_terminal_fonts(cx: &mut App) {
    if cx.has_global::<TerminalFontsRegistered>() {
        return;
    }
    cx.set_global(TerminalFontsRegistered);
    let _ = cx.text_system().add_fonts(vec![
        Cow::Borrowed(GEIST_MONO_REGULAR),
        Cow::Borrowed(GEIST_MONO_ITALIC),
        Cow::Borrowed(NOTO_SYMBOLS_2),
        Cow::Borrowed(SYMBOLS_NERD_MONO),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlyphFontChoice {
    Primary,
    Nerd,
    Symbols,
    SystemFallback,
}

#[derive(Clone)]
pub struct ResolvedTerminalFonts {
    pub regular: Font,
    pub bold: Font,
    pub italic: Font,
    pub bold_italic: Font,
    pub nerd: Font,
    pub symbols: Font,
    pub regular_id: FontId,
    pub bold_id: FontId,
    pub italic_id: FontId,
    pub bold_italic_id: FontId,
    pub nerd_id: Option<FontId>,
    pub symbols_id: Option<FontId>,
    pub cell_w: f32,
    pub cell_h: f32,
}

struct CachedTerminalFonts(Arc<ResolvedTerminalFonts>);
impl Global for CachedTerminalFonts {}

/// Returns `true` for Private Use Area & Nerd Font icon codepoints where `Symbols Nerd Font Mono`
/// should take priority over any incidental glyph in the primary monospace font.
fn is_nerd_icon_codepoint(ch: char) -> bool {
    matches!(
        ch as u32,
        0x23FB..=0x23FE
            | 0x2B58
            | 0xE000..=0xF8FF
            | 0xF0000..=0x10FFFF
    )
}

impl ResolvedTerminalFonts {
    /// Returns the per-`App` cached terminal font + cell metrics bundle, resolving CoreText
    /// font families at most once per `App` lifetime (O(1) on every prepaint/paint frame).
    pub fn cached(window: &Window, cx: &mut App) -> Arc<Self> {
        if let Some(cached) = cx.try_global::<CachedTerminalFonts>() {
            return Arc::clone(&cached.0);
        }
        register_terminal_fonts(cx);
        let resolved = Arc::new(Self::resolve(window));
        cx.set_global(CachedTerminalFonts(Arc::clone(&resolved)));
        resolved
    }

    pub fn resolve(window: &Window) -> Self {
        let ts = window.text_system();
        let fallbacks = FontFallbacks::from_fonts(vec![
            TERMINAL_FONT_NERD.to_string(),
            TERMINAL_FONT_SYMBOLS.to_string(),
            "Menlo".to_string(),
        ]);

        let make_font = |family: &str, weight: FontWeight, style: FontStyle| Font {
            family: family.to_string().into(),
            features: Default::default(),
            fallbacks: Some(fallbacks.clone()),
            weight,
            style,
        };

        let all = ts.all_font_names();
        let has_family = |name: &str| all.iter().any(|n| n.eq_ignore_ascii_case(name));

        let primary_family = if has_family(TERMINAL_FONT_PRIMARY) {
            TERMINAL_FONT_PRIMARY
        } else {
            "Menlo"
        };

        let regular = make_font(primary_family, FontWeight::NORMAL, FontStyle::Normal);
        let bold = make_font(primary_family, FontWeight::BOLD, FontStyle::Normal);
        let italic = make_font(primary_family, FontWeight::NORMAL, FontStyle::Italic);
        let bold_italic = make_font(primary_family, FontWeight::BOLD, FontStyle::Italic);

        let nerd = Font {
            family: TERMINAL_FONT_NERD.into(),
            features: Default::default(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };
        let symbols = Font {
            family: TERMINAL_FONT_SYMBOLS.into(),
            features: Default::default(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };

        let regular_id = ts.resolve_font(&regular);
        let bold_id = ts.resolve_font(&bold);
        let italic_id = ts.resolve_font(&italic);
        let bold_italic_id = ts.resolve_font(&bold_italic);

        // Verify the resolved font actually contains Nerd / Symbols glyphs rather than falling
        // back to `.SystemUIFont`.
        let probe_size = px(TERMINAL_FONT_SIZE_PX);
        let nerd_id = has_family(TERMINAL_FONT_NERD)
            .then(|| ts.resolve_font(&nerd))
            .filter(|&id| ts.advance(id, probe_size, '\u{E7A8}').is_ok());
        let symbols_id = has_family(TERMINAL_FONT_SYMBOLS)
            .then(|| ts.resolve_font(&symbols))
            .filter(|&id| ts.advance(id, probe_size, '\u{28FF}').is_ok());

        let measure_run = TextRun {
            len: 1,
            font: regular.clone(),
            color: rgb(0x111111).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped_m = ts.shape_line("M".into(), px(TERMINAL_FONT_SIZE_PX), &[measure_run], None);
        let raw_w: f32 = shaped_m.width.into();
        let raw_h: f32 = (shaped_m.ascent + shaped_m.descent).into();
        let cell_w = raw_w.max(6.0);
        // Subtle 2px vertical breathing room for code/prose; box-drawing, blocks, Braille,
        // and Powerline separators are rendered geometrically across full `[0..cell_h]` edges.
        let cell_h = (raw_h + 2.0).ceil().max(14.0);

        Self {
            regular,
            bold,
            italic,
            bold_italic,
            nerd,
            symbols,
            regular_id,
            bold_id,
            italic_id,
            bold_italic_id,
            nerd_id,
            symbols_id,
            cell_w,
            cell_h,
        }
    }

    pub fn primary_for(&self, bold: bool, italic: bool) -> (&Font, FontId) {
        match (bold, italic) {
            (false, false) => (&self.regular, self.regular_id),
            (true, false) => (&self.bold, self.bold_id),
            (false, true) => (&self.italic, self.italic_id),
            (true, true) => (&self.bold_italic, self.bold_italic_id),
        }
    }

    /// Selects the exact font for a cell's leading character:
    /// - ASCII -> primary (`Geist Mono`)
    /// - Nerd Font / PUA icon ranges -> `Symbols Nerd Font Mono` first, then `Geist Mono`, then `Noto Sans Symbols 2`
    /// - Other Unicode -> `Geist Mono` -> `Symbols Nerd Font Mono` -> `Noto Sans Symbols 2` -> CoreText system fallback
    pub fn font_for_char(
        &self,
        window: &Window,
        ch: char,
        bold: bool,
        italic: bool,
    ) -> (&Font, GlyphFontChoice) {
        let (primary, primary_id) = self.primary_for(bold, italic);
        if ch.is_ascii() {
            return (primary, GlyphFontChoice::Primary);
        }
        let ts = window.text_system();
        let probe_size = px(TERMINAL_FONT_SIZE_PX);

        if is_nerd_icon_codepoint(ch) {
            if let Some(nerd_id) = self.nerd_id
                && ts.advance(nerd_id, probe_size, ch).is_ok()
            {
                return (&self.nerd, GlyphFontChoice::Nerd);
            }
            if ts.advance(primary_id, probe_size, ch).is_ok() {
                return (primary, GlyphFontChoice::Primary);
            }
            if let Some(sym_id) = self.symbols_id
                && ts.advance(sym_id, probe_size, ch).is_ok()
            {
                return (&self.symbols, GlyphFontChoice::Symbols);
            }
            return (primary, GlyphFontChoice::SystemFallback);
        }

        if ts.advance(primary_id, probe_size, ch).is_ok() {
            return (primary, GlyphFontChoice::Primary);
        }
        if let Some(nerd_id) = self.nerd_id
            && ts.advance(nerd_id, probe_size, ch).is_ok()
        {
            return (&self.nerd, GlyphFontChoice::Nerd);
        }
        if let Some(sym_id) = self.symbols_id
            && ts.advance(sym_id, probe_size, ch).is_ok()
        {
            return (&self.symbols, GlyphFontChoice::Symbols);
        }
        (primary, GlyphFontChoice::SystemFallback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nerd_icon_codepoint_classifier_covers_nvim_and_pua_ranges() {
        assert!(is_nerd_icon_codepoint('\u{E0B0}')); // Powerline
        assert!(is_nerd_icon_codepoint('\u{E7A8}')); // Rust devicon
        assert!(is_nerd_icon_codepoint('\u{F115}')); // FA folder
        assert!(is_nerd_icon_codepoint('\u{F024B}')); // Material Design folder (astral plane)
        assert!(is_nerd_icon_codepoint('\u{23FB}')); // IEC power
        assert!(!is_nerd_icon_codepoint('A'));
        assert!(!is_nerd_icon_codepoint('│'));
    }
}
