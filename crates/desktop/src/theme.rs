//! Monochrome-first, accent-informed visual theme for Superapp v2.
//!
//! Designed around Windows Phone / Swiss editorial typography: calm tonal
//! monochrome surfaces, refined softness (no heavy square 1pt black boxes),
//! and restrained semantic accents for focus, preview, active, and danger.

use gpui::{BoxShadow, Hsla, point, px, rgb, rgba};
use superapp_core::Tone;

pub const FONT_SANS: &str = "Helvetica Neue";
pub const FONT_MONO: &str = "Menlo";

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,

    // Monochrome surface hierarchy
    pub canvas: Hsla,
    pub chrome_bg: Hsla,
    pub panel_focused_bg: Hsla,
    pub panel_bg: Hsla,
    pub panel_preview_bg: Hsla,
    pub sidebar_bg: Hsla,
    pub card_bg: Hsla,
    pub card_hover_bg: Hsla,
    pub inset_bg: Hsla,
    pub footer_bg: Hsla,
    pub overlay_scrim: Hsla,
    pub overlay_bg: Hsla,

    // Hairlines & borders
    pub border: Hsla,
    pub border_subtle: Hsla,
    pub border_strong: Hsla,

    // Typography inks
    pub ink: Hsla,
    pub ink_secondary: Hsla,
    pub ink_muted: Hsla,
    pub ink_on_accent: Hsla,

    // Semantic accents (used sparingly for strong signal)
    pub accent_primary: Hsla,
    pub accent_primary_soft: Hsla,
    pub accent_preview: Hsla,
    pub accent_preview_soft: Hsla,
    pub accent_positive: Hsla,
    pub accent_positive_soft: Hsla,
    pub accent_warning: Hsla,
    pub accent_warning_soft: Hsla,
    pub accent_danger: Hsla,
    pub accent_danger_soft: Hsla,

    // Selection & keycaps
    pub selection_bg: Hsla,
    pub row_selected_bg: Hsla,
    pub keycap_bg: Hsla,
    pub keycap_border: Hsla,
}

impl Theme {
    pub fn for_mode(dark: bool) -> Self {
        if dark {
            Self::dark()
        } else {
            Self::light()
        }
    }

    pub fn light() -> Self {
        Self {
            dark: false,
            canvas: rgb(0xf1f1ee).into(),
            chrome_bg: rgb(0xf6f6f3).into(),
            panel_focused_bg: rgb(0xffffff).into(),
            panel_bg: rgb(0xfafaf8).into(),
            panel_preview_bg: rgb(0xfffefb).into(),
            sidebar_bg: rgb(0xe9e9e4).into(),
            card_bg: rgb(0xffffff).into(),
            card_hover_bg: rgb(0xf4f4f0).into(),
            inset_bg: rgb(0xf4f4f1).into(),
            footer_bg: rgb(0xf8f8f6).into(),
            overlay_scrim: rgba(0x11121466).into(),
            overlay_bg: rgb(0xffffff).into(),

            border: rgb(0xdfdfd9).into(),
            border_subtle: rgb(0xebebea).into(),
            border_strong: rgb(0xc9c9c2).into(),

            ink: rgb(0x121316).into(),
            ink_secondary: rgb(0x4b4e57).into(),
            ink_muted: rgb(0x828691).into(),
            ink_on_accent: rgb(0xffffff).into(),

            accent_primary: rgb(0x2563eb).into(),
            accent_primary_soft: rgba(0x2563eb1c).into(),
            accent_preview: rgb(0xd97706).into(),
            accent_preview_soft: rgba(0xd977061e).into(),
            accent_positive: rgb(0x059669).into(),
            accent_positive_soft: rgba(0x0596691c).into(),
            accent_warning: rgb(0xb45309).into(),
            accent_warning_soft: rgba(0xb453091a).into(),
            accent_danger: rgb(0xdc2626).into(),
            accent_danger_soft: rgba(0xdc26261a).into(),

            selection_bg: rgba(0x2563eb38).into(),
            row_selected_bg: rgba(0x1213160d).into(),
            keycap_bg: rgb(0xefefe9).into(),
            keycap_border: rgb(0xd8d8d0).into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            dark: true,
            canvas: rgb(0x0d0e11).into(),
            chrome_bg: rgb(0x111318).into(),
            panel_focused_bg: rgb(0x16181f).into(),
            panel_bg: rgb(0x12141a).into(),
            panel_preview_bg: rgb(0x17181d).into(),
            sidebar_bg: rgb(0x101217).into(),
            card_bg: rgb(0x191c24).into(),
            card_hover_bg: rgb(0x20242e).into(),
            inset_bg: rgb(0x111318).into(),
            footer_bg: rgb(0x13151b).into(),
            overlay_scrim: rgba(0x050608aa).into(),
            overlay_bg: rgb(0x181b22).into(),

            border: rgb(0x262a35).into(),
            border_subtle: rgb(0x1e212b).into(),
            border_strong: rgb(0x363b49).into(),

            ink: rgb(0xf2f4f8).into(),
            ink_secondary: rgb(0xa6acb9).into(),
            ink_muted: rgb(0x6c7280).into(),
            ink_on_accent: rgb(0x0b0d11).into(),

            accent_primary: rgb(0x60a5fa).into(),
            accent_primary_soft: rgba(0x60a5fa26).into(),
            accent_preview: rgb(0xfbbf24).into(),
            accent_preview_soft: rgba(0xfbbf2426).into(),
            accent_positive: rgb(0x34d399).into(),
            accent_positive_soft: rgba(0x34d39924).into(),
            accent_warning: rgb(0xf59e0b).into(),
            accent_warning_soft: rgba(0xf59e0b24).into(),
            accent_danger: rgb(0xf87171).into(),
            accent_danger_soft: rgba(0xf8717126).into(),

            selection_bg: rgba(0x60a5fa42).into(),
            row_selected_bg: rgba(0xffffff12).into(),
            keycap_bg: rgb(0x212530).into(),
            keycap_border: rgb(0x333948).into(),
        }
    }

    pub fn tone_fg(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::Neutral => self.ink_secondary,
            Tone::Primary => self.accent_primary,
            Tone::Preview => self.accent_preview,
            Tone::Positive => self.accent_positive,
            Tone::Warning => self.accent_warning,
            Tone::Danger => self.accent_danger,
        }
    }

    pub fn tone_soft_bg(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::Neutral => self.inset_bg,
            Tone::Primary => self.accent_primary_soft,
            Tone::Preview => self.accent_preview_soft,
            Tone::Positive => self.accent_positive_soft,
            Tone::Warning => self.accent_warning_soft,
            Tone::Danger => self.accent_danger_soft,
        }
    }

    pub fn panel_shadow(&self, focused: bool) -> Vec<BoxShadow> {
        if self.dark {
            if focused {
                vec![BoxShadow {
                    color: rgba(0x00000066).into(),
                    offset: point(px(0.0), px(8.0)),
                    blur_radius: px(24.0),
                    spread_radius: px(0.0),
                }]
            } else {
                vec![BoxShadow {
                    color: rgba(0x00000033).into(),
                    offset: point(px(0.0), px(2.0)),
                    blur_radius: px(8.0),
                    spread_radius: px(0.0),
                }]
            }
        } else if focused {
            vec![
                BoxShadow {
                    color: rgba(0x12131614).into(),
                    offset: point(px(0.0), px(10.0)),
                    blur_radius: px(28.0),
                    spread_radius: px(-4.0),
                },
                BoxShadow {
                    color: rgba(0x1213160a).into(),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(3.0),
                    spread_radius: px(0.0),
                },
            ]
        } else {
            vec![BoxShadow {
                color: rgba(0x12131608).into(),
                offset: point(px(0.0), px(2.0)),
                blur_radius: px(8.0),
                spread_radius: px(0.0),
            }]
        }
    }

    pub fn overlay_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: rgba(if self.dark { 0x00000099 } else { 0x1213162b }).into(),
            offset: point(px(0.0), px(18.0)),
            blur_radius: px(48.0),
            spread_radius: px(-8.0),
        }]
    }
}
