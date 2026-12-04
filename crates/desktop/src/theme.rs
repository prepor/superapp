//! True neutral monochrome visual theme for Superapp v2.
//!
//! Dark mode is intentionally omitted. 95%+ of the interface is pure neutral
//! monochrome (white, grays, black). Color is reserved surgically for two
//! genuine signals only:
//! - `alert`  (#D9381E): destructive actions, filter errors, urgent warnings
//! - `signal` (#1A56DB): tiny unread / live-attention dot ONLY

use gpui::{BoxShadow, Hsla, point, px, rgb, rgba};
use superapp_core::Tone;

pub const FONT_SANS: &str = ".SystemUIFont";
pub const FONT_KEYCAP: &str = ".SystemUIFont";
pub const FONT_MONO: &str = "Menlo";

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    // Pure neutral monochrome surfaces
    pub canvas: Hsla,
    pub panel_focused_bg: Hsla,
    pub panel_bg: Hsla,
    pub sidebar_bg: Hsla,
    pub inset_bg: Hsla,
    pub hover_bg: Hsla,
    pub cursor_bg: Hsla,
    pub marked_bg: Hsla,
    pub footer_bg: Hsla,
    pub overlay_scrim: Hsla,
    pub overlay_bg: Hsla,

    // Pure neutral hairlines & borders
    pub border_focused: Hsla,
    pub border_preview: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,

    // Pure neutral typography inks
    pub ink: Hsla,
    pub ink_secondary: Hsla,
    pub ink_muted: Hsla,
    pub ink_inverse: Hsla,

    // Monochrome selection, keycaps & Overview surfaces
    pub text_selection_bg: Hsla,
    pub keycap_bg: Hsla,
    pub keycap_border: Hsla,
    pub drop_highlight_bg: Hsla,
    pub drop_zone_bg: Hsla,
    pub drop_zone_hover_bg: Hsla,
    pub frosted_surface_bg: Hsla,
    pub switcher_border_subtle: Hsla,

    // Surgical accents ONLY
    pub alert: Hsla,
    pub alert_soft: Hsla,
    pub signal: Hsla,
}

impl Default for Theme {
    fn default() -> Self {
        Self::monochrome()
    }
}

impl Theme {
    pub fn monochrome() -> Self {
        Self {
            canvas: rgb(0xf2f2f2).into(),
            panel_focused_bg: rgb(0xffffff).into(),
            panel_bg: rgb(0xfafafa).into(),
            sidebar_bg: rgb(0xebebeb).into(),
            inset_bg: rgb(0xf5f5f5).into(),
            hover_bg: rgb(0xf7f7f7).into(),
            cursor_bg: rgb(0xeaeaea).into(),
            marked_bg: rgb(0xdedede).into(),
            footer_bg: rgb(0xf8f8f8).into(),
            overlay_scrim: rgba(0x11111148).into(),
            overlay_bg: rgb(0xffffff).into(),

            border_focused: rgb(0x181818).into(),
            border_preview: rgb(0xbcbcbc).into(),
            border: rgb(0xe0e0e0).into(),
            border_subtle: rgb(0xebebeb).into(),

            ink: rgb(0x111111).into(),
            ink_secondary: rgb(0x525252).into(),
            ink_muted: rgb(0x8a8a8a).into(),
            ink_inverse: rgb(0xffffff).into(),

            text_selection_bg: rgba(0x11111124).into(),
            keycap_bg: rgb(0xededed).into(),
            keycap_border: rgb(0xd8d8d8).into(),
            drop_highlight_bg: rgb(0xe7e7e7).into(),
            drop_zone_bg: rgba(0xebebebd4).into(),
            drop_zone_hover_bg: rgb(0xe2e2e2).into(),
            frosted_surface_bg: rgba(0xfffffff0).into(),
            switcher_border_subtle: rgba(0x11111126).into(),

            alert: rgb(0xd9381e).into(),
            alert_soft: rgba(0xd9381e14).into(),
            signal: rgb(0x1a56db).into(),
        }
    }

    pub fn tone_fg(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::Neutral => self.ink_secondary,
            Tone::Strong => self.ink,
            Tone::Signal => self.signal,
            Tone::Alert => self.alert,
        }
    }

    pub fn tone_soft_bg(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::Neutral => self.inset_bg,
            Tone::Strong => self.cursor_bg,
            Tone::Signal => self.inset_bg,
            Tone::Alert => self.alert_soft,
        }
    }

    pub fn panel_shadow(&self, focused: bool) -> Vec<BoxShadow> {
        if focused {
            vec![BoxShadow {
                color: rgba(0x00000010).into(),
                offset: point(px(0.0), px(6.0)),
                blur_radius: px(20.0),
                spread_radius: px(-4.0),
            }]
        } else {
            Vec::new()
        }
    }

    pub fn overlay_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: rgba(0x00000024).into(),
            offset: point(px(0.0), px(14.0)),
            blur_radius: px(36.0),
            spread_radius: px(-6.0),
        }]
    }

    /// Layered leftward elevation shadow giving the Sidebar an "above floating" plane
    /// feel over the Main stage, scaled smoothly by slide progress and Overview zoom.
    pub fn sidebar_shadow(&self, open_progress: f32, scale: f32) -> Vec<BoxShadow> {
        let s = open_progress.clamp(0.0, 1.0);
        if s <= 0.01 {
            return Vec::new();
        }
        let sc = scale.clamp(0.15, 1.0);
        vec![
            BoxShadow {
                color: Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.10 * s,
                },
                offset: point(px(-2.0 * sc), px(0.0)),
                blur_radius: px(8.0 * sc),
                spread_radius: px(0.0),
            },
            BoxShadow {
                color: Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.16 * s,
                },
                offset: point(px(-10.0 * sc), px(0.0)),
                blur_radius: px(32.0 * sc),
                spread_radius: px(-2.0 * sc),
            },
        ]
    }
}
