//! Native GPUI / Metal renderer for `Brick::Terminal`:
//! - Inline monochrome Find bar (`Cmd+F`) with match counter and `↑`/`↓` navigation
//! - Direct Metal cell-grid `Element` (`ScaledSubtree`-safe for 60/120 FPS Overview zoom)
//! - Batched background quads + per-row `ShapedLine` cache keyed by row content hash
//! - SGR/X10 mouse reporting (`Shift+drag` override for local selection)
//! - `Cmd+Hover` link underline + `Cmd+Click` OSC 8 & plain-text URL launch
//! - `EntityInputHandler` cursor rect & IME preedit overlay

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, CursorStyle, DispatchPhase, Edges, Element, ElementId,
    ElementInputHandler, Entity, FontWeight, GlobalElementId, Hitbox, HitboxBehavior, Hsla,
    InspectorElementId, IntoElement, LayoutId, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollWheelEvent, ShapedLine, SharedString,
    Style, TextRun, UnderlineStyle, Window, div, fill, point, prelude::*, px, quad, rgb, size,
};
use superapp_core::{PanelId, TerminalBrickModel};
use superapp_terminal::{
    CellMark, CursorVisualStyle, FrameCell, FrameCursor, FrameRow, HoveredLink, LIGHT_BG_FOCUSED,
    LIGHT_BG_UNFOCUSED, LIGHT_MATCH_BG, LIGHT_SELECTION_BG, MouseGeometry, RgbColor,
    TerminalFrame, TerminalSession, Underline, VtMods, VtMouseAction, VtMouseButton,
    VtMousePosition,
};

use crate::fonts::{GlyphFontChoice, ResolvedTerminalFonts};
use crate::render_ui::BlockEvent;
use crate::shell::SuperappShell;
use crate::terminal_glyphs::{is_geometric_glyph, paint_geometric_glyph};
use crate::text_input::{EditableText, SharedCursor};
use crate::theme::{FONT_MONO, Theme};

const GRID_PAD: f32 = 10.0;
const TERMINAL_FONT_SIZE: f32 = 13.0;
const STATUS_STRIP_H: f32 = 24.0;
const MAX_ROW_CACHE_ENTRIES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RowCacheKey {
    row_hash: u64,
    cursor_x: Option<u16>,
    cursor_block_focused: bool,
    unfocused_surface: bool,
}

#[derive(Clone)]
struct CachedRowSegments {
    segments: Vec<(f32, ShapedLine)>,
}

/// Per-panel transient UI state kept outside `ShellState` so mouse hover, scroll remainder,
/// and CoreText line shaping stay at 120 FPS with zero state-machine churn.
#[derive(Default)]
pub struct TerminalViewState {
    pub hovered_link: Option<HoveredLink>,
    pub selecting: bool,
    pub mouse_pressed: bool,
    pub scroll_accum_y: f32,
    pub last_resize: Option<(u16, u16, u32, u32)>,
    pub last_resize_at: Option<Instant>,
    pub last_cursor_bounds: Option<Bounds<Pixels>>,
    pub last_grid_bounds: Option<Bounds<Pixels>>,
    pub last_cell_size: Option<(f32, f32)>,
    row_cache: HashMap<RowCacheKey, CachedRowSegments>,
}

impl TerminalViewState {
    pub fn clear_hover(&mut self) -> bool {
        self.hovered_link.take().is_some()
    }
}

pub type SharedTerminalViewState = Rc<RefCell<TerminalViewState>>;

fn rgb_to_hsla(c: RgbColor) -> Hsla {
    let packed = (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b);
    rgb(packed).into()
}

fn rgb_to_hsla_alpha(c: RgbColor, alpha: f32) -> Hsla {
    let mut h = rgb_to_hsla(c);
    h.a = alpha;
    h
}

fn mods_to_vt(mods: Modifiers) -> VtMods {
    let mut out = VtMods::empty();
    if mods.shift {
        out |= VtMods::SHIFT;
    }
    if mods.control {
        out |= VtMods::CTRL;
    }
    if mods.alt {
        out |= VtMods::ALT;
    }
    if mods.platform {
        out |= VtMods::SUPER;
    }
    out
}

fn mouse_btn_to_vt(btn: MouseButton) -> Option<VtMouseButton> {
    match btn {
        MouseButton::Left => Some(VtMouseButton::Left),
        MouseButton::Right => Some(VtMouseButton::Right),
        MouseButton::Middle => Some(VtMouseButton::Middle),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_terminal_brick<F>(
    panel_id: PanelId,
    model: &TerminalBrickModel,
    session: Option<Arc<TerminalSession>>,
    view_state: SharedTerminalViewState,
    shell_entity: Entity<SuperappShell>,
    focus_handle: gpui::FocusHandle,
    ime_marked: Option<String>,
    find_cursor: &SharedCursor,
    is_focused: bool,
    interactive: bool,
    is_zoomed: bool,
    allow_ime: bool,
    is_animating: bool,
    corner_radius: f32,
    card_is_bright: bool,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut Window, &mut App) + Clone + 'static,
{
    if !model.desktop_supported {
        return div()
            .flex_1()
            .w_full()
            .min_h_0()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(22.0))
                    .font_weight(FontWeight::LIGHT)
                    .text_color(theme.ink)
                    .child("Terminal"),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(theme.ink_secondary)
                    .child(
                        model
                            .status
                            .clone()
                            .unwrap_or_else(|| "Terminal is available on macOS Desktop only.".into()),
                    ),
            )
            .into_any_element();
    }

    let find_bar: Option<AnyElement> = if model.find_open {
        let count_text = match model.find_matches {
            Some((_, 0)) if !model.find_query.is_empty() => "no matches".to_string(),
            Some((at, total)) if total > 0 => format!("{at} of {total}"),
            _ => String::new(),
        };
        let on_focus_find = on_event.clone();
        let on_older = on_event.clone();
        let on_newer = on_event.clone();
        let on_close = on_event.clone();
        let cursor_clone = find_cursor.clone();
        let find_active = interactive && is_focused && model.find_focused && allow_ime;
        let query_str = if find_active
            && let Some(ref marked) = ime_marked
            && !marked.is_empty()
        {
            let mut preview = model.find_query.clone();
            let pos = find_cursor.borrow().head.min(preview.len());
            if preview.is_char_boundary(pos) {
                preview.insert_str(pos, marked);
            } else {
                preview.push_str(marked);
            }
            preview
        } else {
            model.find_query.clone()
        };

        Some(
            div()
                .id(SharedString::from(format!("term-find-{}", panel_id.0)))
                .flex_none()
                .w_full()
                .px(px(12.0))
                .py(px(7.0))
                .rounded_t(px(corner_radius))
                .bg(theme.footer_bg)
                .border_b_1()
                .border_color(theme.border)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_focus_find(BlockEvent::TerminalFocusFind { panel_id }, window, cx);
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(theme.panel_focused_bg)
                        .border_1()
                        .border_color(if find_active {
                            theme.border_focused
                        } else {
                            theme.border
                        })
                        .font_family(FONT_MONO)
                        .text_size(px(12.0))
                        .text_color(theme.ink)
                        .child(
                            EditableText::new(
                                format!("term-find-input-{}", panel_id.0),
                                query_str,
                                Some("find in output…".into()),
                                cursor_clone,
                                find_active,
                                theme.text_selection_bg,
                                theme.ink,
                                theme.ink_muted,
                            )
                            .on_focus({
                                let cb = on_event.clone();
                                move |window, cx| {
                                    cb(BlockEvent::TerminalFocusFind { panel_id }, window, cx);
                                }
                            }),
                        ),
                )
                .when(!count_text.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_none()
                            .font_family(FONT_MONO)
                            .text_size(px(11.0))
                            .text_color(theme.ink_secondary)
                            .child(count_text),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("term-find-prev-{}", panel_id.0)))
                        .flex_none()
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.panel_focused_bg)
                        .text_size(px(11.0))
                        .text_color(theme.ink)
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_older(
                                BlockEvent::TerminalFindStep {
                                    panel_id,
                                    older: true,
                                },
                                window,
                                cx,
                            );
                        })
                        .child("↑"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("term-find-next-{}", panel_id.0)))
                        .flex_none()
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.panel_focused_bg)
                        .text_size(px(11.0))
                        .text_color(theme.ink)
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_newer(
                                BlockEvent::TerminalFindStep {
                                    panel_id,
                                    older: false,
                                },
                                window,
                                cx,
                            );
                        })
                        .child("↓"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("term-find-close-{}", panel_id.0)))
                        .flex_none()
                        .px(px(6.0))
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .text_size(px(12.0))
                        .text_color(theme.ink_muted)
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_close(BlockEvent::TerminalCloseFind { panel_id }, window, cx);
                        })
                        .child("×"),
                )
                .into_any_element(),
        )
    } else {
        None
    };

    let status_strip: Option<AnyElement> = model.status.as_ref().map(|status| {
        let is_err = !(status == "exited (0)"
            || status.starts_with("exited: exit code: 0")
            || status.starts_with("exited: 0")
            || status.starts_with("shell exited: exit code: 0"));
        div()
            .flex_none()
            .w_full()
            .h(px(STATUS_STRIP_H))
            .px(px(10.0))
            .rounded_b(px(corner_radius))
            .bg(theme.inset_bg)
            .border_t_1()
            .border_color(theme.border_subtle)
            .flex()
            .items_center()
            .font_family(FONT_MONO)
            .text_size(px(11.0))
            .text_color(if is_err {
                theme.alert
            } else {
                theme.ink_secondary
            })
            .overflow_hidden()
            .whitespace_nowrap()
            .child(status.clone())
            .into_any_element()
    });

    let frame = session
        .as_ref()
        .map(|s| s.snapshot().frame)
        .unwrap_or_else(|| Arc::new(demo_frame_from_lines(&model.demo_lines)));

    let has_find_bar = find_bar.is_some();
    let has_status_strip = status_strip.is_some();

    let grid = TerminalGridElement {
        panel_id,
        session,
        frame,
        view_state,
        shell_entity,
        focus_handle,
        ime_marked: if interactive && is_focused && allow_ime && !model.find_focused {
            ime_marked
        } else {
            None
        },
        is_focused,
        card_is_bright,
        corner_radius,
        has_find_bar,
        has_status_strip,
        owns_ime: interactive && is_focused && allow_ime && !is_zoomed,
        find_focused: model.find_focused,
        interactive: interactive && !is_zoomed,
        is_zoomed,
        is_animating,
        on_event: Rc::new(on_event),
    };

    div()
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .when_some(find_bar, |d, bar| d.child(bar))
        .child(grid)
        .when_some(status_strip, |d, st| d.child(st))
        .into_any_element()
}

type BlockEventCb = Rc<dyn Fn(BlockEvent, &mut Window, &mut App)>;

struct TerminalGridElement {
    panel_id: PanelId,
    session: Option<Arc<TerminalSession>>,
    frame: Arc<TerminalFrame>,
    view_state: SharedTerminalViewState,
    shell_entity: Entity<SuperappShell>,
    focus_handle: gpui::FocusHandle,
    ime_marked: Option<String>,
    is_focused: bool,
    card_is_bright: bool,
    corner_radius: f32,
    has_find_bar: bool,
    has_status_strip: bool,
    owns_ime: bool,
    find_focused: bool,
    interactive: bool,
    is_zoomed: bool,
    is_animating: bool,
    on_event: BlockEventCb,
}

struct GridPrepaintState {
    hitbox: Hitbox,
    fonts: Arc<ResolvedTerminalFonts>,
    cell_w: f32,
    cell_h: f32,
}

impl IntoElement for TerminalGridElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TerminalGridElement {
    type RequestLayoutState = ();
    type PrepaintState = GridPrepaintState;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(SharedString::from(format!(
            "terminal-grid-{}",
            self.panel_id.0
        ))))
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            ..Default::default()
        };
        style.size.width = gpui::relative(1.0).into();
        style.size.height = gpui::relative(1.0).into();
        style.min_size.height = px(0.0).into();
        style.min_size.width = px(0.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let fonts = ResolvedTerminalFonts::cached(window, cx);
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;

        // Live PTY resize ONLY when interactive at 1:1 (NEVER during Overview zoom or spring
        // animations!). Debounced to 40ms after initial mount so Sidebar slides & window drag
        // produce a single clean SIGWINCH + reflow instead of 60/sec storms.
        if self.interactive && !self.is_zoomed && !self.is_animating
            && let Some(ref sess) = self.session
        {
            let bw: f32 = bounds.size.width.into();
            let bh: f32 = bounds.size.height.into();
            let inner_w = (bw - GRID_PAD * 2.0).max(cell_w * 2.0);
            let inner_h = (bh - GRID_PAD * 2.0).max(cell_h);
            let cols = (inner_w / cell_w).floor().clamp(2.0, 1000.0) as u16;
            let rows = (inner_h / cell_h).floor().clamp(1.0, 1000.0) as u16;
            let cw = cell_w.round().max(1.0) as u32;
            let ch = cell_h.round().max(1.0) as u32;
            let next = (cols, rows, cw, ch);
            let mut st = self.view_state.borrow_mut();
            if st.last_resize != Some(next) {
                let cooldown_ok = st.last_resize.is_none()
                    || st
                        .last_resize_at
                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(40));
                if cooldown_ok {
                    st.last_resize = Some(next);
                    st.last_resize_at = Some(Instant::now());
                    sess.resize(cols, rows, cw, ch);
                } else {
                    window.request_animation_frame();
                }
            }
        }

        // Track cursor bounds for macOS IME candidate popup positioning.
        let cursor_rect = if let Some(cursor) = self.frame.cursor {
            Bounds {
                origin: point(
                    bounds.origin.x + px(GRID_PAD + f32::from(cursor.x) * cell_w),
                    bounds.origin.y + px(GRID_PAD + f32::from(cursor.y) * cell_h),
                ),
                size: size(px(cell_w), px(cell_h)),
            }
        } else {
            Bounds {
                origin: point(bounds.origin.x + px(GRID_PAD), bounds.origin.y + px(GRID_PAD)),
                size: size(px(cell_w), px(cell_h)),
            }
        };
        {
            let mut st = self.view_state.borrow_mut();
            st.last_cursor_bounds = Some(cursor_rect);
            if self.interactive && !self.is_zoomed {
                st.last_grid_bounds = Some(bounds);
                st.last_cell_size = Some((cell_w, cell_h));
            }
        }

        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        GridPrepaintState {
            hitbox,
            fonts,
            cell_w,
            cell_h,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let cell_w = prepaint.cell_w;
        let cell_h = prepaint.cell_h;
        let base_surface = if self.card_is_bright {
            LIGHT_BG_FOCUSED
        } else {
            LIGHT_BG_UNFOCUSED
        };
        let frame_default_bg = self.frame.background;
        let surface_bg = if frame_default_bg == LIGHT_BG_FOCUSED {
            base_surface
        } else {
            frame_default_bg
        };

        // Register GPUI EntityInputHandler during paint (debug_assert_paint!) ONLY when no
        // modal/overlay/Overview/switcher is open, covering BOTH the PTY grid and the Find bar.
        if self.owns_ime {
            let ime_bounds = if self.find_focused {
                Bounds {
                    origin: point(bounds.origin.x + px(GRID_PAD), bounds.origin.y - px(28.0)),
                    size: size(px(120.0), px(22.0)),
                }
            } else {
                self.view_state
                    .borrow()
                    .last_cursor_bounds
                    .unwrap_or(bounds)
            };
            window.handle_input(
                &self.focus_handle,
                ElementInputHandler::new(ime_bounds, self.shell_entity.clone()),
                cx,
            );
        }

        // 1. Paint grid surface background ONLY when it overrides the outer rounded card surface
        //    (e.g., OSC 11 custom terminal background), matching the card's exact inner corner radii
        //    so square quads NEVER bleed over the panel card's rounded corners!
        if surface_bg != base_surface {
            let top_r = if self.has_find_bar {
                0.0
            } else {
                self.corner_radius
            };
            let bot_r = if self.has_status_strip {
                0.0
            } else {
                self.corner_radius
            };
            window.paint_quad(quad(
                bounds,
                gpui::Corners {
                    top_left: px(top_r),
                    top_right: px(top_r),
                    bottom_right: px(bot_r),
                    bottom_left: px(bot_r),
                },
                rgb_to_hsla(surface_bg),
                Edges::default(),
                gpui::transparent_black(),
                gpui::BorderStyle::Solid,
            ));
        }

        let hovered_link = self.view_state.borrow().hovered_link.clone();
        let cursor = self.frame.cursor;
        let unfocused_surface = !self.card_is_bright;
        let grid_origin_x = (f32::from(bounds.origin.x) + GRID_PAD).round();
        let grid_origin_y = (f32::from(bounds.origin.y) + GRID_PAD).round();

        // 2. Paint cell backgrounds (batched per-row runs), pixel-perfect geometric box/block/
        //    Braille/Powerline glyphs, cached per-row ShapedLines, decorations, links, and cursor.
        for (row_idx, row) in self.frame.rows_data.iter().enumerate() {
            let y0 = grid_origin_y + ((row_idx as f32) * cell_h).round();
            let y1 = grid_origin_y + (((row_idx + 1) as f32) * cell_h).round();
            let y_px = px(y0);
            let row_h = (y1 - y0).max(1.0);
            let cursor_on_row = cursor.filter(|c| usize::from(c.y) == row_idx);

            // Pass A: batched non-default background quads snapped to exact grid boundaries.
            paint_row_backgrounds(
                row,
                grid_origin_x,
                y0,
                y1,
                cell_w,
                surface_bg,
                self.frame.foreground,
                cursor_on_row,
                self.is_focused,
                window,
            );

            // Pass B1: pixel-perfect geometric box-drawing, block elements, Braille & Powerline.
            paint_row_geometric_glyphs(
                row,
                grid_origin_x,
                y0,
                y1,
                cell_w,
                surface_bg,
                cursor_on_row,
                self.is_focused,
                window,
            );

            // Pass B2: cached shaped text runs for this row (GPUI `ShapedLine::paint` centers
            // text vertically inside `line_height = px(row_h)` — no double baseline shift!).
            let cache_key = RowCacheKey {
                row_hash: row.hash,
                cursor_x: cursor_on_row
                    .filter(|c| self.is_focused && c.style == CursorVisualStyle::Block)
                    .map(|c| c.x),
                cursor_block_focused: self.is_focused,
                unfocused_surface,
            };
            let segments = {
                let mut st = self.view_state.borrow_mut();
                if let Some(hit) = st.row_cache.get(&cache_key) {
                    hit.segments.clone()
                } else {
                    let built = build_row_segments(
                        row,
                        &prepaint.fonts,
                        cell_w,
                        surface_bg,
                        cursor_on_row,
                        self.is_focused,
                        window,
                    );
                    if st.row_cache.len() >= MAX_ROW_CACHE_ENTRIES {
                        st.row_cache.clear();
                    }
                    st.row_cache.insert(
                        cache_key,
                        CachedRowSegments {
                            segments: built.clone(),
                        },
                    );
                    built
                }
            };

            for (x_offset, shaped) in &segments {
                let _ = shaped.paint(
                    point(px(grid_origin_x + *x_offset), y_px),
                    px(row_h),
                    window,
                    cx,
                );
            }

            // Pass C: cell underlines & strikethroughs.
            paint_row_decorations(
                row,
                grid_origin_x,
                y_px,
                cell_w,
                row_h,
                surface_bg,
                cursor_on_row,
                self.is_focused,
                window,
            );

            // Pass D: hovered Cmd+Click link underline.
            if let Some(ref link) = hovered_link {
                for span in &link.spans {
                    if usize::from(span.row) == row_idx {
                        let lx0 = col_x(grid_origin_x, usize::from(span.start_col), cell_w);
                        let lx1 = col_x(grid_origin_x, usize::from(span.end_col) + 1, cell_w);
                        window.paint_quad(fill(
                            Bounds {
                                origin: point(px(lx0), px(y1 - 1.5)),
                                size: size(px((lx1 - lx0).max(1.0)), px(1.0)),
                            },
                            rgb_to_hsla(self.frame.foreground),
                        ));
                    }
                }
            }

            // Pass E: non-block cursor or unfocused hollow block outline.
            if let Some(c) = cursor_on_row {
                let cx0 = col_x(grid_origin_x, usize::from(c.x), cell_w);
                let span_cols = if row
                    .cells
                    .get(usize::from(c.x))
                    .is_some_and(|cell| cell.wide)
                {
                    2usize
                } else {
                    1usize
                };
                let cx1 = col_x(grid_origin_x, usize::from(c.x) + span_cols, cell_w);
                let cell_span = (cx1 - cx0).max(1.0);
                let cx_px = px(cx0);
                match (self.is_focused, c.style) {
                    (true, CursorVisualStyle::Block) => {
                        // Already painted as inverted block in Pass A & B.
                    }
                    (false, CursorVisualStyle::Block) => {
                        window.paint_quad(quad(
                            Bounds {
                                origin: point(cx_px, y_px),
                                size: size(px(cell_span), px(row_h)),
                            },
                            gpui::Corners::default(),
                            gpui::transparent_black(),
                            Edges::all(px(1.5)),
                            rgb(0x8a8a8a),
                            gpui::BorderStyle::Solid,
                        ));
                    }
                    (_, CursorVisualStyle::Underline) => {
                        let col = if self.is_focused {
                            rgb_to_hsla(c.color)
                        } else {
                            rgb(0x8a8a8a).into()
                        };
                        window.paint_quad(fill(
                            Bounds {
                                origin: point(cx_px, px(y1 - 2.0)),
                                size: size(px(cell_span), px(2.0)),
                            },
                            col,
                        ));
                    }
                    (_, CursorVisualStyle::Bar | _) => {
                        let col = if self.is_focused {
                            rgb_to_hsla(c.color)
                        } else {
                            rgb(0x8a8a8a).into()
                        };
                        window.paint_quad(fill(
                            Bounds {
                                origin: point(cx_px, y_px),
                                size: size(px(2.0), px(row_h)),
                            },
                            col,
                        ));
                    }
                }
            }
        }

        // 3. Paint active IME preedit composition overlay right at the cursor cell.
        if let Some(ref marked) = self.ime_marked
            && !marked.is_empty()
            && let Some(c) = cursor
        {
            let origin = point(
                px(col_x(grid_origin_x, usize::from(c.x), cell_w)),
                px(grid_origin_y + (f32::from(c.y) * cell_h).round()),
            );
            let run = TextRun {
                len: marked.len(),
                font: prepaint.fonts.regular.clone(),
                color: rgb_to_hsla(self.frame.foreground),
                background_color: None,
                underline: Some(UnderlineStyle {
                    thickness: px(1.5),
                    color: Some(rgb_to_hsla(self.frame.foreground)),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(
                SharedString::from(marked.clone()),
                px(TERMINAL_FONT_SIZE),
                &[run],
                None,
            );
            let w: f32 = shaped.width.into();
            window.paint_quad(fill(
                Bounds {
                    origin,
                    size: size(px(w.max(cell_w)), px(cell_h)),
                },
                rgb_to_hsla(surface_bg),
            ));
            let _ = shaped.paint(origin, px(cell_h), window, cx);
        }

        if !self.interactive {
            return;
        }

        // Set pointer cursor style (`PointingHand` on Cmd-hovered link, `IBeam` over text grid).
        if hovered_link.is_some() {
            window.set_cursor_style(CursorStyle::PointingHand, &prepaint.hitbox);
        } else if !self.frame.mouse_tracking {
            window.set_cursor_style(CursorStyle::IBeam, &prepaint.hitbox);
        }

        let Some(session) = self.session.clone() else {
            return;
        };
        let enc_cell_w = cell_w.round().max(1.0) as u32;
        let enc_cell_h = cell_h.round().max(1.0) as u32;
        let frame_cols = self.frame.cols.max(1);
        let frame_rows = self.frame.rows.max(1);
        let geom = MouseGeometry {
            screen_width: u32::from(frame_cols) * enc_cell_w + (GRID_PAD as u32) * 2,
            screen_height: u32::from(frame_rows) * enc_cell_h + (GRID_PAD as u32) * 2,
            cell_width: enc_cell_w,
            cell_height: enc_cell_h,
            pad_px: GRID_PAD as u32,
        };
        let mouse_tracking = self.frame.mouse_tracking;

        // Rescale pixel coordinates by `(enc_cell_w / cell_w)` so Ghostty's integer-cell mouse
        // encoder maps EVERY painted column 0..cols identically with zero fractional-advance drift.
        let cell_from_pos = move |pos: Point<Pixels>| -> (u16, u16, VtMousePosition) {
            let lx: f32 = (pos.x - bounds.origin.x).into();
            let ly: f32 = (pos.y - bounds.origin.y).into();
            let col_f = (lx - GRID_PAD) / cell_w;
            let row_f = (ly - GRID_PAD) / cell_h;
            let col = col_f
                .floor()
                .clamp(0.0, f32::from(frame_cols.saturating_sub(1))) as u16;
            let row = row_f
                .floor()
                .clamp(0.0, f32::from(frame_rows.saturating_sub(1))) as u16;
            let mx = col_f * (enc_cell_w as f32) + GRID_PAD;
            let my = row_f * (enc_cell_h as f32) + GRID_PAD;
            (col, row, VtMousePosition { x: mx, y: my })
        };

        // MouseDown
        {
            let hitbox = prepaint.hitbox.clone();
            let sess = Arc::clone(&session);
            let vs = self.view_state.clone();
            let on_event = self.on_event.clone();
            let panel_id = self.panel_id;
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                    return;
                }
                // Always focus this terminal grid & blur Find bar (keeping Find open).
                on_event(BlockEvent::TerminalFocusGrid { panel_id }, window, cx);
                let (col, row, mpos) = cell_from_pos(ev.position);

                // Cmd+Click opens OSC 8 hyperlink or plain-text URL safely (lock-free cached lookup!).
                if ev.button == MouseButton::Left
                    && ev.modifiers.platform
                    && let Some(link) = sess.link_at_cached(col, row)
                {
                    cx.stop_propagation();
                    on_event(
                        BlockEvent::OpenExternalUrl {
                            panel_id,
                            url: link.url,
                        },
                        window,
                        cx,
                    );
                    return;
                }

                // TUI mouse reporting (bypassed when Shift is held so local selection always works).
                if mouse_tracking
                    && !ev.modifiers.shift
                    && let Some(btn) = mouse_btn_to_vt(ev.button)
                {
                    vs.borrow_mut().mouse_pressed = true;
                    sess.send_mouse(
                        VtMouseAction::Press,
                        Some(btn),
                        mods_to_vt(ev.modifiers),
                        mpos,
                        geom,
                        true,
                    );
                    cx.stop_propagation();
                    return;
                }

                if ev.button == MouseButton::Left {
                    vs.borrow_mut().selecting = true;
                    sess.select(col, row, true, ev.click_count as u32);
                    cx.stop_propagation();
                }
            });
        }

        // MouseMove
        {
            let hitbox = prepaint.hitbox.clone();
            let sess = Arc::clone(&session);
            let vs = self.view_state.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let hovered = hitbox.is_hovered(window);
                let (selecting, mouse_pressed) = {
                    let st = vs.borrow();
                    (st.selecting, st.mouse_pressed)
                };

                // Update Cmd+Hover link underline (lock-free <10us on cached TerminalFrame!).
                if hovered && ev.modifiers.platform && !selecting {
                    let (col, row, _) = cell_from_pos(ev.position);
                    let next = sess.link_at_cached(col, row);
                    let mut st = vs.borrow_mut();
                    if st.hovered_link != next {
                        st.hovered_link = next;
                        window.refresh();
                    }
                    return;
                } else if vs.borrow().hovered_link.is_some() {
                    vs.borrow_mut().hovered_link = None;
                    window.refresh();
                }

                if selecting {
                    let ly: f32 = (ev.position.y - bounds.origin.y).into();
                    let bh: f32 = bounds.size.height.into();
                    if ly < GRID_PAD {
                        sess.scroll_viewport(-1);
                    } else if ly > bh - GRID_PAD {
                        sess.scroll_viewport(1);
                    }
                    let (col, row, _) = cell_from_pos(ev.position);
                    sess.select(col, row, false, 1);
                    cx.stop_propagation();
                    return;
                }

                if hovered && mouse_tracking && !ev.modifiers.shift {
                    let (_, _, mpos) = cell_from_pos(ev.position);
                    let btn = ev.pressed_button.and_then(mouse_btn_to_vt);
                    sess.send_mouse(
                        VtMouseAction::Motion,
                        btn,
                        mods_to_vt(ev.modifiers),
                        mpos,
                        geom,
                        mouse_pressed || btn.is_some(),
                    );
                }
            });
        }

        // MouseUp: ALWAYS send release if a mouse press was sent to the TUI, even if Shift is
        // now held at release time (prevents stuck button state in vim/tmux/htop).
        {
            let sess = Arc::clone(&session);
            let vs = self.view_state.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _window, _cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let (was_selecting, was_pressed) = {
                    let mut st = vs.borrow_mut();
                    let s = st.selecting;
                    let p = st.mouse_pressed;
                    st.selecting = false;
                    st.mouse_pressed = false;
                    (s, p)
                };
                if was_pressed && mouse_tracking
                    && let Some(btn) = mouse_btn_to_vt(ev.button)
                {
                    let (_, _, mpos) = cell_from_pos(ev.position);
                    sess.send_mouse(
                        VtMouseAction::Release,
                        Some(btn),
                        mods_to_vt(ev.modifiers),
                        mpos,
                        geom,
                        false,
                    );
                }
                let _ = was_selecting;
            });
        }

        // ScrollWheel: vertical scroll ALWAYS belongs to the terminal (including Shift+Wheel for
        // local scrollback override); only dominant horizontal trackpad swipes pan Main Stage.
        {
            let hitbox = prepaint.hitbox.clone();
            let sess = Arc::clone(&session);
            let vs = self.view_state.clone();
            window.on_mouse_event(move |ev: &ScrollWheelEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                    return;
                }
                let delta = ev.delta.pixel_delta(px(cell_h * 3.0));
                let dx: f32 = delta.x.into();
                let dy: f32 = delta.y.into();
                if dx.abs() > 0.5 && dx.abs() >= dy.abs() * 0.9 {
                    return;
                }
                if dy.abs() <= 0.1 {
                    return;
                }
                cx.stop_propagation();
                let lines = {
                    let mut st = vs.borrow_mut();
                    // GPUI macOS: dy > 0 scrolls content down (viewport UP = negative Ghostty delta).
                    st.scroll_accum_y -= dy / cell_h.max(1.0);
                    let whole = st.scroll_accum_y.trunc() as isize;
                    st.scroll_accum_y -= whole as f32;
                    whole
                };
                if lines != 0 {
                    if ev.modifiers.shift {
                        sess.scroll_viewport(lines);
                    } else {
                        let (_, _, mpos) = cell_from_pos(ev.position);
                        sess.scroll_wheel(lines, mods_to_vt(ev.modifiers), mpos, geom);
                    }
                }
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_cell_bg(
    cell: &FrameCell,
    surface_bg: RgbColor,
    default_fg: RgbColor,
    is_cursor_block: bool,
    cursor_color: RgbColor,
) -> Option<RgbColor> {
    if is_cursor_block {
        return Some(cursor_color);
    }
    match cell.mark {
        CellMark::Current => return Some(default_fg),
        CellMark::Match => return Some(LIGHT_MATCH_BG),
        CellMark::None => {}
    }
    if cell.selected {
        return Some(LIGHT_SELECTION_BG);
    }
    if cell.has_explicit_bg && cell.bg != surface_bg {
        return Some(cell.bg);
    }
    None
}

#[inline]
fn col_x(grid_origin_x: f32, col: usize, cell_w: f32) -> f32 {
    grid_origin_x + ((col as f32) * cell_w).round()
}

#[allow(clippy::too_many_arguments)]
fn paint_row_backgrounds(
    row: &FrameRow,
    grid_origin_x: f32,
    y0: f32,
    y1: f32,
    cell_w: f32,
    surface_bg: RgbColor,
    default_fg: RgbColor,
    cursor_on_row: Option<FrameCursor>,
    is_focused: bool,
    window: &mut Window,
) {
    let row_h = (y1 - y0).max(1.0);
    let mut run_start: Option<(usize, RgbColor)> = None;
    let cursor_block_x = cursor_on_row
        .filter(|c| is_focused && c.style == CursorVisualStyle::Block)
        .map(|c| (usize::from(c.x), c.color));

    for (x, cell) in row.cells.iter().enumerate() {
        let (is_cblock, ccolor) = match cursor_block_x {
            Some((cx, col)) if cx == x => (true, col),
            _ => (false, default_fg),
        };
        let bg = resolve_cell_bg(cell, surface_bg, default_fg, is_cblock, ccolor);
        match (run_start, bg) {
            (Some((start, cur)), Some(next)) if cur == next => {
                // Extend current batched background quad.
                let _ = start;
            }
            (Some((start, cur)), next) => {
                let x0 = col_x(grid_origin_x, start, cell_w);
                let x1 = col_x(grid_origin_x, x, cell_w);
                window.paint_quad(fill(
                    Bounds {
                        origin: point(px(x0), px(y0)),
                        size: size(px((x1 - x0).max(1.0)), px(row_h)),
                    },
                    rgb_to_hsla(cur),
                ));
                run_start = next.map(|c| (x, c));
            }
            (None, next) => {
                run_start = next.map(|c| (x, c));
            }
        }
    }

    if let Some((start, cur)) = run_start {
        let x0 = col_x(grid_origin_x, start, cell_w);
        let x1 = col_x(grid_origin_x, row.cells.len(), cell_w);
        window.paint_quad(fill(
            Bounds {
                origin: point(px(x0), px(y0)),
                size: size(px((x1 - x0).max(1.0)), px(row_h)),
            },
            rgb_to_hsla(cur),
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_row_geometric_glyphs(
    row: &FrameRow,
    grid_origin_x: f32,
    y0: f32,
    y1: f32,
    cell_w: f32,
    surface_bg: RgbColor,
    cursor_on_row: Option<FrameCursor>,
    is_focused: bool,
    window: &mut Window,
) {
    let cursor_block_x = cursor_on_row
        .filter(|c| is_focused && c.style == CursorVisualStyle::Block)
        .map(|c| usize::from(c.x));

    for (x, cell) in row.cells.iter().enumerate() {
        if cell.spacer || cell.invisible || cell.text.is_empty() {
            continue;
        }
        let mut chars = cell.text.chars();
        let Some(ch) = chars.next() else {
            continue;
        };
        if chars.next().is_some() || !is_geometric_glyph(ch) {
            continue;
        }
        let is_cblock = cursor_block_x == Some(x);
        let color = effective_cell_fg(cell, surface_bg, is_cblock);
        let x0 = col_x(grid_origin_x, x, cell_w);
        let x1 = col_x(grid_origin_x, x + if cell.wide { 2 } else { 1 }, cell_w);
        paint_geometric_glyph(ch, x0, y0, x1, y1, cell_w, color, window);
    }
}

fn effective_cell_fg(
    cell: &FrameCell,
    surface_bg: RgbColor,
    is_cursor_block: bool,
) -> Hsla {
    let base = if is_cursor_block || cell.mark == CellMark::Current {
        surface_bg
    } else {
        cell.fg
    };
    if cell.faint {
        rgb_to_hsla_alpha(base, 0.55)
    } else {
        rgb_to_hsla(base)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_row_segments(
    row: &FrameRow,
    fonts: &ResolvedTerminalFonts,
    cell_w: f32,
    surface_bg: RgbColor,
    cursor_on_row: Option<FrameCursor>,
    is_focused: bool,
    window: &Window,
) -> Vec<(f32, ShapedLine)> {
    let mut segments = Vec::new();
    let font_size = px(TERMINAL_FONT_SIZE);
    let cursor_block_x = cursor_on_row
        .filter(|c| is_focused && c.style == CursorVisualStyle::Block)
        .map(|c| usize::from(c.x));

    let mut run_start_col: Option<usize> = None;
    let mut run_buf = String::new();
    let mut run_key: Option<(Hsla, bool, bool)> = None;

    let flush_run = |segments: &mut Vec<(f32, ShapedLine)>,
                     start_col: &mut Option<usize>,
                     buf: &mut String,
                     key: &mut Option<(Hsla, bool, bool)>| {
        if let (Some(col0), Some((color, bold, italic))) = (*start_col, *key)
            && !buf.is_empty()
        {
            let (font, _) = fonts.primary_for(bold, italic);
            let tr = TextRun {
                len: buf.len(),
                font: font.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(
                SharedString::from(std::mem::take(buf)),
                font_size,
                &[tr],
                None,
            );
            segments.push((((col0 as f32) * cell_w).round(), shaped));
        } else {
            buf.clear();
        }
        *start_col = None;
        *key = None;
    };

    for (x, cell) in row.cells.iter().enumerate() {
        if cell.spacer || cell.invisible || cell.text.is_empty() || cell.text == " " {
            flush_run(&mut segments, &mut run_start_col, &mut run_buf, &mut run_key);
            continue;
        }
        let is_cblock = cursor_block_x == Some(x);
        let color = effective_cell_fg(cell, surface_bg, is_cblock);
        let first_ch = cell.text.chars().next().unwrap_or(' ');
        let is_multi_codepoint = cell.text.chars().nth(1).is_some();

        // Single-codepoint geometric box-drawing, block elements, Braille, and Powerline cells
        // are painted pixel-exact in `paint_row_geometric_glyphs` (skip font shaping).
        if !is_multi_codepoint && is_geometric_glyph(first_ch) {
            flush_run(&mut segments, &mut run_start_col, &mut run_buf, &mut run_key);
            continue;
        }

        let (chosen_font, choice) =
            fonts.font_for_char(window, first_ch, cell.bold, cell.italic);

        // Wide cells, fallback-font glyphs (Nerd Font / Noto Symbols 2 / CJK / Emoji), and
        // multi-codepoint grapheme clusters are positioned at exact cell column coordinates so
        // columns NEVER drift. Nerd Font icons expand cleanly into a trailing space (Ghostty-style)
        // or scale to fit a tight 1-cell slot without colliding with adjacent characters.
        if cell.wide || choice != GlyphFontChoice::Primary || is_multi_codepoint {
            flush_run(&mut segments, &mut run_start_col, &mut run_buf, &mut run_key);
            let next_is_blank = !cell.wide
                && row.cells.get(x + 1).is_some_and(|n| {
                    !n.spacer
                        && (n.text.is_empty() || n.text == " ")
                        && n.has_explicit_bg == cell.has_explicit_bg
                        && (!n.has_explicit_bg || n.bg == cell.bg)
                        && n.selected == cell.selected
                        && n.mark == cell.mark
                });
            let available_w = if cell.wide || (choice == GlyphFontChoice::Nerd && next_is_blank) {
                cell_w * 2.0
            } else {
                cell_w
            };
            let tr = TextRun {
                len: cell.text.len(),
                font: chosen_font.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let mut shaped = window.text_system().shape_line(
                SharedString::from(cell.text.clone()),
                font_size,
                std::slice::from_ref(&tr),
                None,
            );
            let shaped_w: f32 = shaped.width.into();
            if shaped_w > available_w + 0.75 && shaped_w > 1.0 {
                // Scale oversized single-cell icons/symbols proportionally so they never overlap
                // the adjacent column while staying crisp and horizontally centered.
                let target_w = available_w;
                let scaled_px = (TERMINAL_FONT_SIZE * (target_w / shaped_w))
                    .clamp(7.5, TERMINAL_FONT_SIZE);
                shaped = window.text_system().shape_line(
                    SharedString::from(cell.text.clone()),
                    px(scaled_px),
                    &[tr],
                    None,
                );
            }
            let final_w: f32 = shaped.width.into();
            let base_x = ((x as f32) * cell_w).round();
            let center_nudge = if choice == GlyphFontChoice::Nerd && !next_is_blank && !cell.wide {
                ((cell_w - final_w) * 0.5).max(-0.5)
            } else {
                0.0
            };
            segments.push((base_x + center_nudge, shaped));
            continue;
        }

        let cell_key = (color, cell.bold, cell.italic);
        if run_key == Some(cell_key) && run_start_col.is_some() {
            run_buf.push_str(&cell.text);
        } else {
            flush_run(&mut segments, &mut run_start_col, &mut run_buf, &mut run_key);
            run_start_col = Some(x);
            run_key = Some(cell_key);
            run_buf.push_str(&cell.text);
        }
    }

    flush_run(&mut segments, &mut run_start_col, &mut run_buf, &mut run_key);
    segments
}

#[allow(clippy::too_many_arguments)]
fn paint_row_decorations(
    row: &FrameRow,
    grid_origin_x: f32,
    y_px: Pixels,
    cell_w: f32,
    cell_h: f32,
    surface_bg: RgbColor,
    cursor_on_row: Option<FrameCursor>,
    is_focused: bool,
    window: &mut Window,
) {
    let cursor_block_x = cursor_on_row
        .filter(|c| is_focused && c.style == CursorVisualStyle::Block)
        .map(|c| usize::from(c.x));

    for (x, cell) in row.cells.iter().enumerate() {
        if cell.spacer {
            continue;
        }
        if cell.underline == Underline::None && !cell.strikethrough {
            continue;
        }
        let col = effective_cell_fg(cell, surface_bg, cursor_block_x == Some(x));
        let x0 = col_x(grid_origin_x, x, cell_w);
        let x1 = col_x(grid_origin_x, x + if cell.wide { 2 } else { 1 }, cell_w);
        let w = (x1 - x0).max(1.0);
        if cell.underline != Underline::None {
            window.paint_quad(fill(
                Bounds {
                    origin: point(px(x0), y_px + px(cell_h - 2.0)),
                    size: size(px(w), px(1.0)),
                },
                col,
            ));
            if cell.underline == Underline::Double {
                window.paint_quad(fill(
                    Bounds {
                        origin: point(px(x0), y_px + px(cell_h - 4.0)),
                        size: size(px(w), px(1.0)),
                    },
                    col,
                ));
            }
        }
        if cell.strikethrough {
            window.paint_quad(fill(
                Bounds {
                    origin: point(px(x0), y_px + px(cell_h * 0.55)),
                    size: size(px(w), px(1.0)),
                },
                col,
            ));
        }
    }
}

fn demo_frame_from_lines(lines: &[String]) -> TerminalFrame {
    let mut rows_data = Vec::with_capacity(lines.len());
    for line in lines {
        let cells: Vec<FrameCell> = line
            .chars()
            .map(|ch| FrameCell {
                text: ch.to_string(),
                fg: superapp_terminal::LIGHT_FG,
                bg: LIGHT_BG_FOCUSED,
                has_explicit_bg: false,
                bold: false,
                italic: false,
                faint: false,
                invisible: false,
                strikethrough: false,
                underline: Underline::None,
                wide: false,
                spacer: false,
                selected: false,
                mark: CellMark::None,
                hyperlink: None,
            })
            .collect();
        rows_data.push(FrameRow {
            cells,
            wrapped: false,
            wrap_continuation: false,
            hash: 0,
        });
    }
    TerminalFrame {
        cols: 80,
        rows: rows_data.len().max(1) as u16,
        rows_data,
        ..TerminalFrame::default()
    }
}
