//! Light monochrome terminal palette matching Superapp v2's light-only aesthetic.
//!
//! Default surface is pure `#FFFFFF` (focused) / `#FAFAFA` (unfocused) with `#111111` ink.
//! ANSI indices 0..15 are tuned for crisp legibility (>= 4.5:1) against a white canvas while
//! preserving OSC 4 runtime overrides and full 256-color / 24-bit RGB truecolor output.

use libghostty_vt::style::{Palette, PaletteIndex, RgbColor};

pub const LIGHT_BG_FOCUSED: RgbColor = RgbColor {
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};

pub const LIGHT_BG_UNFOCUSED: RgbColor = RgbColor {
    r: 0xFA,
    g: 0xFA,
    b: 0xFA,
};

pub const LIGHT_FG: RgbColor = RgbColor {
    r: 0x11,
    g: 0x11,
    b: 0x11,
};

pub const LIGHT_CURSOR: RgbColor = RgbColor {
    r: 0x11,
    g: 0x11,
    b: 0x11,
};

/// Neutral monochrome selection wash (matching `Theme::text_selection_bg` over `#FFFFFF`).
pub const LIGHT_SELECTION_BG: RgbColor = RgbColor {
    r: 0xE3,
    g: 0xE3,
    b: 0xE3,
};

/// Neutral monochrome wash for non-current search matches.
pub const LIGHT_MATCH_BG: RgbColor = RgbColor {
    r: 0xEA,
    g: 0xEA,
    b: 0xEA,
};

/// High-contrast light-background ANSI 0..15 palette overlaid on Ghostty's 256-color palette.
pub fn light_ansi_palette() -> Palette {
    let mut palette = Palette::default();

    // Normal ANSI 0..7
    palette.set(
        PaletteIndex::BLACK,
        RgbColor {
            r: 0x11,
            g: 0x11,
            b: 0x11,
        },
    );
    palette.set(
        PaletteIndex::RED,
        RgbColor {
            r: 0xC4,
            g: 0x2B,
            b: 0x1C,
        },
    );
    palette.set(
        PaletteIndex::GREEN,
        RgbColor {
            r: 0x1A,
            g: 0x7F,
            b: 0x37,
        },
    );
    palette.set(
        PaletteIndex::YELLOW,
        RgbColor {
            r: 0x9A,
            g: 0x67,
            b: 0x00,
        },
    );
    palette.set(
        PaletteIndex::BLUE,
        RgbColor {
            r: 0x09,
            g: 0x69,
            b: 0xDA,
        },
    );
    palette.set(
        PaletteIndex::MAGENTA,
        RgbColor {
            r: 0x82,
            g: 0x50,
            b: 0xDF,
        },
    );
    palette.set(
        PaletteIndex::CYAN,
        RgbColor {
            r: 0x1B,
            g: 0x7C,
            b: 0x83,
        },
    );
    palette.set(
        PaletteIndex::WHITE,
        RgbColor {
            r: 0x57,
            g: 0x60,
            b: 0x6A,
        },
    );

    // Bright ANSI 8..15
    palette.set(
        PaletteIndex::BRIGHT_BLACK,
        RgbColor {
            r: 0x6E,
            g: 0x77,
            b: 0x81,
        },
    );
    palette.set(
        PaletteIndex::BRIGHT_RED,
        RgbColor {
            r: 0xD9,
            g: 0x38,
            b: 0x1E,
        },
    );
    palette.set(
        PaletteIndex::BRIGHT_GREEN,
        RgbColor {
            r: 0x11,
            g: 0x63,
            b: 0x29,
        },
    );
    palette.set(
        PaletteIndex::BRIGHT_YELLOW,
        RgbColor {
            r: 0x7D,
            g: 0x4E,
            b: 0x00,
        },
    );
    palette.set(
        PaletteIndex::BRIGHT_BLUE,
        RgbColor {
            r: 0x1A,
            g: 0x56,
            b: 0xDB,
        },
    );
    palette.set(
        PaletteIndex::BRIGHT_MAGENTA,
        RgbColor {
            r: 0x66,
            g: 0x39,
            b: 0xBA,
        },
    );
    palette.set(
        PaletteIndex::BRIGHT_CYAN,
        RgbColor {
            r: 0x13,
            g: 0x60,
            b: 0x68,
        },
    );
    palette.set(
        PaletteIndex::BRIGHT_WHITE,
        RgbColor {
            r: 0x42,
            g: 0x4A,
            b: 0x53,
        },
    );

    palette
}
