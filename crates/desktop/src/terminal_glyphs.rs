//! Pixel-perfect geometric Metal rendering for terminal box-drawing (`U+2500..=U+257F`),
//! block elements (`U+2580..=U+259F`), Neovim vertical bars (`⎸`, `⎹`), Braille graphs
//! (`U+2800..=U+28FF`), and Powerline separators (`U+E0B0..=U+E0BF`).
//!
//! Drawing these cells directly as snapped Metal quads & paths spanning full `[x0..x1] x [y0..y1]`
//! cell boundaries eliminates vertical/horizontal gaps in `btop`, `nvim`, `tmux`, and `lualine`
//! at any line height or zoom level.

use gpui::{Bounds, Hsla, PathBuilder, Window, fill, point, px, size};

/// Returns `true` if `ch` is rendered geometrically at full cell bounds instead of via font shaping.
#[inline]
pub fn is_geometric_glyph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x23B8..=0x23B9
            | 0x2500..=0x259F
            | 0x2800..=0x28FF
            | 0xE0B0..=0xE0BF
    )
}

#[inline]
fn quad_rect(x0: f32, y0: f32, x1: f32, y1: f32, color: Hsla, window: &mut Window) {
    let w = x1 - x0;
    let h = y1 - y0;
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    window.paint_quad(fill(
        Bounds {
            origin: point(px(x0), px(y0)),
            size: size(px(w), px(h)),
        },
        color,
    ));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    None,
    Light,
    Heavy,
    Double,
}

/// Paints a single geometric terminal glyph inside exact pixel-snapped cell bounds `[x0..x1] x [y0..y1]`.
#[allow(clippy::too_many_arguments)]
pub fn paint_geometric_glyph(
    ch: char,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    cell_w: f32,
    color: Hsla,
    window: &mut Window,
) {
    let w = (x1 - x0).max(1.0);
    let h = (y1 - y0).max(1.0);
    let t_light = (cell_w / 7.5).round().max(1.0);
    let t_heavy = (t_light * 2.0).max(2.0);
    let cx_light = x0 + ((w - t_light) * 0.5).floor();
    let cy_light = y0 + ((h - t_light) * 0.5).floor();

    match ch {
        // Neovim thin vertical box lines outside U+2500..259F.
        '\u{23B8}' => {
            quad_rect(x0, y0, (x0 + t_light).min(x1), y1, color, window);
            return;
        }
        '\u{23B9}' => {
            quad_rect((x1 - t_light).max(x0), y0, x1, y1, color, window);
            return;
        }
        // Braille patterns (`btop` CPU/memory/net graphs): crisp 2x4 dot matrix.
        '\u{2800}'..='\u{28FF}' => {
            paint_braille((ch as u32 - 0x2800) as u8, x0, y0, x1, y1, color, window);
            return;
        }
        // Powerline arrows, rounded caps, and slanted separators (full cell height, zero seam).
        '\u{E0B0}'..='\u{E0BF}' => {
            paint_powerline(ch, x0, y0, x1, y1, t_light, color, window);
            return;
        }
        // Block elements (`btop` gauges & `nvim` thin borders `▏`, `▕`, `▎`, `▍`, `█`).
        '\u{2580}'..='\u{259F}' => {
            paint_block_element(ch, x0, y0, x1, y1, color, window);
            return;
        }
        // Rounded box corners (`btop` and `nvim` Telescope/Lazy/WhichKey floating windows).
        '\u{256D}' | '\u{256E}' | '\u{256F}' | '\u{2570}' => {
            paint_rounded_corner(ch, x0, y0, x1, y1, cx_light, cy_light, t_light, color, window);
            return;
        }
        // Diagonal box lines.
        '\u{2571}' | '\u{2572}' | '\u{2573}' => {
            paint_diagonal(ch, x0, y0, x1, y1, t_light, color, window);
            return;
        }
        // Dashed horizontal & vertical lines (`nvim` indent-blankline / subtle splits).
        '\u{2504}'..='\u{250B}' | '\u{254C}'..='\u{254F}' => {
            paint_dashed_box(ch, x0, y0, x1, y1, cx_light, cy_light, t_light, t_heavy, color, window);
            return;
        }
        _ => {}
    }

    if let Some((up, right, down, left)) = box_edges(ch) {
        paint_box_edges(
            up, right, down, left, x0, y0, x1, y1, cx_light, cy_light, t_light, t_heavy, color,
            window,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_box_edges(
    up: Edge,
    right: Edge,
    down: Edge,
    left: Edge,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    cx_light: f32,
    cy_light: f32,
    t_light: f32,
    t_heavy: f32,
    color: Hsla,
    window: &mut Window,
) {
    let w = x1 - x0;
    let h = y1 - y0;
    let cx_heavy = x0 + ((w - t_heavy) * 0.5).floor();
    let cy_heavy = y0 + ((h - t_heavy) * 0.5).floor();
    let d_off = (t_light * 1.5).round().max(1.0);
    let vx_l = (cx_light - d_off).max(x0);
    let vx_r = (cx_light + d_off).min(x1 - t_light);
    let hy_t = (cy_light - d_off).max(y0);
    let hy_b = (cy_light + d_off).min(y1 - t_light);

    let has_double_v = up == Edge::Double || down == Edge::Double;
    let has_double_h = left == Edge::Double || right == Edge::Double;
    let has_heavy_v = up == Edge::Heavy || down == Edge::Heavy;
    let has_heavy_h = left == Edge::Heavy || right == Edge::Heavy;

    // Horizontal extent of the center junction box.
    let jx0 = if has_double_v {
        vx_l
    } else if has_heavy_v {
        cx_heavy
    } else {
        cx_light
    };
    let jx1 = if has_double_v {
        vx_r + t_light
    } else if has_heavy_v {
        cx_heavy + t_heavy
    } else {
        cx_light + t_light
    };
    let jy0 = if has_double_h {
        hy_t
    } else if has_heavy_h {
        cy_heavy
    } else {
        cy_light
    };
    let jy1 = if has_double_h {
        hy_b + t_light
    } else if has_heavy_h {
        cy_heavy + t_heavy
    } else {
        cy_light + t_light
    };

    // Vertical strokes (up / down).
    match (up, down) {
        (Edge::Double, Edge::Double) => {
            // Left vertical rail: continuous unless only right double connects cleanly,
            // split cleanly at horizontal double junctions so double crosses stay open inside.
            if left == Edge::Double {
                quad_rect(vx_l, y0, vx_l + t_light, hy_t + t_light, color, window);
                quad_rect(vx_l, hy_b, vx_l + t_light, y1, color, window);
            } else {
                quad_rect(vx_l, y0, vx_l + t_light, y1, color, window);
            }
            if right == Edge::Double {
                quad_rect(vx_r, y0, vx_r + t_light, hy_t + t_light, color, window);
                quad_rect(vx_r, hy_b, vx_r + t_light, y1, color, window);
            } else {
                quad_rect(vx_r, y0, vx_r + t_light, y1, color, window);
            }
        }
        (Edge::Light, Edge::Light) => {
            quad_rect(cx_light, y0, cx_light + t_light, y1, color, window);
        }
        (Edge::Heavy, Edge::Heavy) => {
            quad_rect(cx_heavy, y0, cx_heavy + t_heavy, y1, color, window);
        }
        _ => {
            match up {
                Edge::Light => quad_rect(cx_light, y0, cx_light + t_light, jy1, color, window),
                Edge::Heavy => quad_rect(cx_heavy, y0, cx_heavy + t_heavy, jy1, color, window),
                Edge::Double => {
                    let y_end_l = if left == Edge::Double { hy_t + t_light } else { jy1 };
                    let y_end_r = if right == Edge::Double { hy_t + t_light } else { jy1 };
                    quad_rect(vx_l, y0, vx_l + t_light, y_end_l, color, window);
                    quad_rect(vx_r, y0, vx_r + t_light, y_end_r, color, window);
                }
                Edge::None => {}
            }
            match down {
                Edge::Light => quad_rect(cx_light, jy0, cx_light + t_light, y1, color, window),
                Edge::Heavy => quad_rect(cx_heavy, jy0, cx_heavy + t_heavy, y1, color, window),
                Edge::Double => {
                    let y_start_l = if left == Edge::Double { hy_b } else { jy0 };
                    let y_start_r = if right == Edge::Double { hy_b } else { jy0 };
                    quad_rect(vx_l, y_start_l, vx_l + t_light, y1, color, window);
                    quad_rect(vx_r, y_start_r, vx_r + t_light, y1, color, window);
                }
                Edge::None => {}
            }
        }
    }

    // Horizontal strokes (left / right).
    match (left, right) {
        (Edge::Double, Edge::Double) => {
            if up == Edge::Double {
                quad_rect(x0, hy_t, vx_l + t_light, hy_t + t_light, color, window);
                quad_rect(vx_r, hy_t, x1, hy_t + t_light, color, window);
            } else {
                quad_rect(x0, hy_t, x1, hy_t + t_light, color, window);
            }
            if down == Edge::Double {
                quad_rect(x0, hy_b, vx_l + t_light, hy_b + t_light, color, window);
                quad_rect(vx_r, hy_b, x1, hy_b + t_light, color, window);
            } else {
                quad_rect(x0, hy_b, x1, hy_b + t_light, color, window);
            }
        }
        (Edge::Light, Edge::Light) => {
            quad_rect(x0, cy_light, x1, cy_light + t_light, color, window);
        }
        (Edge::Heavy, Edge::Heavy) => {
            quad_rect(x0, cy_heavy, x1, cy_heavy + t_heavy, color, window);
        }
        _ => {
            match left {
                Edge::Light => quad_rect(x0, cy_light, jx1, cy_light + t_light, color, window),
                Edge::Heavy => quad_rect(x0, cy_heavy, jx1, cy_heavy + t_heavy, color, window),
                Edge::Double => {
                    let x_end_t = if up == Edge::Double { vx_l + t_light } else { jx1 };
                    let x_end_b = if down == Edge::Double { vx_l + t_light } else { jx1 };
                    quad_rect(x0, hy_t, x_end_t, hy_t + t_light, color, window);
                    quad_rect(x0, hy_b, x_end_b, hy_b + t_light, color, window);
                }
                Edge::None => {}
            }
            match right {
                Edge::Light => quad_rect(jx0, cy_light, x1, cy_light + t_light, color, window),
                Edge::Heavy => quad_rect(jx0, cy_heavy, x1, cy_heavy + t_heavy, color, window),
                Edge::Double => {
                    let x_start_t = if up == Edge::Double { vx_r } else { jx0 };
                    let x_start_b = if down == Edge::Double { vx_r } else { jx0 };
                    quad_rect(x_start_t, hy_t, x1, hy_t + t_light, color, window);
                    quad_rect(x_start_b, hy_b, x1, hy_b + t_light, color, window);
                }
                Edge::None => {}
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_rounded_corner(
    ch: char,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    cx_light: f32,
    cy_light: f32,
    t_light: f32,
    color: Hsla,
    window: &mut Window,
) {
    let cx = cx_light + t_light * 0.5;
    let cy = cy_light + t_light * 0.5;
    let rx = ((x1 - cx).min(cx - x0)).max(1.5);
    let ry = ((y1 - cy).min(cy - y0)).max(1.5);
    let r = rx.min(ry);

    let mut pb = PathBuilder::stroke(px(t_light));
    match ch {
        // ╭ down and right
        '\u{256D}' => {
            pb.move_to(point(px(cx), px(y1)));
            pb.line_to(point(px(cx), px(cy + r)));
            pb.curve_to(point(px(cx + r), px(cy)), point(px(cx), px(cy)));
            pb.line_to(point(px(x1), px(cy)));
        }
        // ╮ down and left
        '\u{256E}' => {
            pb.move_to(point(px(x0), px(cy)));
            pb.line_to(point(px(cx - r), px(cy)));
            pb.curve_to(point(px(cx), px(cy + r)), point(px(cx), px(cy)));
            pb.line_to(point(px(cx), px(y1)));
        }
        // ╯ up and left
        '\u{256F}' => {
            pb.move_to(point(px(cx), px(y0)));
            pb.line_to(point(px(cx), px(cy - r)));
            pb.curve_to(point(px(cx - r), px(cy)), point(px(cx), px(cy)));
            pb.line_to(point(px(x0), px(cy)));
        }
        // ╰ up and right
        '\u{2570}' => {
            pb.move_to(point(px(cx), px(y0)));
            pb.line_to(point(px(cx), px(cy - r)));
            pb.curve_to(point(px(cx + r), px(cy)), point(px(cx), px(cy)));
            pb.line_to(point(px(x1), px(cy)));
        }
        _ => return,
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_diagonal(
    ch: char,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    t_light: f32,
    color: Hsla,
    window: &mut Window,
) {
    let mut pb = PathBuilder::stroke(px(t_light));
    if matches!(ch, '\u{2571}' | '\u{2573}') {
        pb.move_to(point(px(x0), px(y1)));
        pb.line_to(point(px(x1), px(y0)));
    }
    if matches!(ch, '\u{2572}' | '\u{2573}') {
        pb.move_to(point(px(x0), px(y0)));
        pb.line_to(point(px(x1), px(y1)));
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_dashed_box(
    ch: char,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    cx_light: f32,
    cy_light: f32,
    t_light: f32,
    t_heavy: f32,
    color: Hsla,
    window: &mut Window,
) {
    let (vertical, count, heavy) = match ch {
        '\u{2504}' => (false, 3usize, false),
        '\u{2505}' => (false, 3, true),
        '\u{2506}' => (true, 3, false),
        '\u{2507}' => (true, 3, true),
        '\u{2508}' => (false, 4, false),
        '\u{2509}' => (false, 4, true),
        '\u{250A}' => (true, 4, false),
        '\u{250B}' => (true, 4, true),
        '\u{254C}' => (false, 2, false),
        '\u{254D}' => (false, 2, true),
        '\u{254E}' => (true, 2, false),
        '\u{254F}' => (true, 2, true),
        _ => return,
    };
    let t = if heavy { t_heavy } else { t_light };
    if vertical {
        let cx = if heavy {
            x0 + (((x1 - x0) - t_heavy) * 0.5).floor()
        } else {
            cx_light
        };
        let step = (y1 - y0) / (count as f32);
        let dash = (step * 0.58).max(1.0);
        for i in 0..count {
            let sy0 = (y0 + (i as f32) * step).round();
            let sy1 = (sy0 + dash).round().min(y1);
            quad_rect(cx, sy0, cx + t, sy1, color, window);
        }
    } else {
        let cy = if heavy {
            y0 + (((y1 - y0) - t_heavy) * 0.5).floor()
        } else {
            cy_light
        };
        let step = (x1 - x0) / (count as f32);
        let dash = (step * 0.58).max(1.0);
        for i in 0..count {
            let sx0 = (x0 + (i as f32) * step).round();
            let sx1 = (sx0 + dash).round().min(x1);
            quad_rect(sx0, cy, sx1, cy + t, color, window);
        }
    }
}

fn paint_block_element(
    ch: char,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: Hsla,
    window: &mut Window,
) {
    let w = x1 - x0;
    let h = y1 - y0;
    let xm = x0 + (w * 0.5).round();
    let ym = y0 + (h * 0.5).round();
    match ch {
        '\u{2580}' => quad_rect(x0, y0, x1, ym, color, window),
        '\u{2581}'..='\u{2588}' => {
            let eighths = (ch as u32 - 0x2580) as f32;
            let top = if eighths >= 8.0 {
                y0
            } else {
                (y1 - (h * eighths / 8.0).round().max(1.0)).max(y0)
            };
            quad_rect(x0, top, x1, y1, color, window);
        }
        '\u{2589}'..='\u{258F}' => {
            let eighths = (0x2590 - ch as u32) as f32; // 7 down to 1
            let right = (x0 + (w * eighths / 8.0).round().max(1.0)).min(x1);
            quad_rect(x0, y0, right, y1, color, window);
        }
        '\u{2590}' => quad_rect(xm, y0, x1, y1, color, window),
        '\u{2591}' => {
            let mut c = color;
            c.a *= 0.25;
            quad_rect(x0, y0, x1, y1, c, window);
        }
        '\u{2592}' => {
            let mut c = color;
            c.a *= 0.50;
            quad_rect(x0, y0, x1, y1, c, window);
        }
        '\u{2593}' => {
            let mut c = color;
            c.a *= 0.75;
            quad_rect(x0, y0, x1, y1, c, window);
        }
        '\u{2594}' => {
            let bot = (y0 + (h / 8.0).round().max(1.0)).min(y1);
            quad_rect(x0, y0, x1, bot, color, window);
        }
        '\u{2595}' => {
            let left = (x1 - (w / 8.0).round().max(1.0)).max(x0);
            quad_rect(left, y0, x1, y1, color, window);
        }
        // Quadrants: bit0=UL, bit1=UR, bit2=LL, bit3=LR.
        '\u{2596}'..='\u{259F}' => {
            let mask: u8 = match ch {
                '\u{2596}' => 0b0100,
                '\u{2597}' => 0b1000,
                '\u{2598}' => 0b0001,
                '\u{2599}' => 0b1101,
                '\u{259A}' => 0b1001,
                '\u{259B}' => 0b0111,
                '\u{259C}' => 0b1011,
                '\u{259D}' => 0b0010,
                '\u{259E}' => 0b0110,
                '\u{259F}' => 0b1110,
                _ => 0,
            };
            if (mask & 0b0001) != 0 {
                quad_rect(x0, y0, xm, ym, color, window);
            }
            if (mask & 0b0010) != 0 {
                quad_rect(xm, y0, x1, ym, color, window);
            }
            if (mask & 0b0100) != 0 {
                quad_rect(x0, ym, xm, y1, color, window);
            }
            if (mask & 0b1000) != 0 {
                quad_rect(xm, ym, x1, y1, color, window);
            }
        }
        _ => {}
    }
}

fn paint_braille(
    bits: u8,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: Hsla,
    window: &mut Window,
) {
    if bits == 0 {
        return;
    }
    const DOT_COORDS: [(u8, usize, usize); 8] = [
        (0x01, 0, 0),
        (0x02, 0, 1),
        (0x04, 0, 2),
        (0x08, 1, 0),
        (0x10, 1, 1),
        (0x20, 1, 2),
        (0x40, 0, 3),
        (0x80, 1, 3),
    ];
    let w = x1 - x0;
    let h = y1 - y0;
    let col_w = w / 2.0;
    let row_h = h / 4.0;
    let pad_x = (col_w * 0.2).max(0.5);
    let pad_y = (row_h * 0.2).max(0.5);
    let dot_w = (col_w - pad_x * 1.5).max(1.5).round();
    let dot_h = (row_h - pad_y * 1.5).max(1.5).round();

    for (mask, c, r) in DOT_COORDS {
        if (bits & mask) != 0 {
            let dx = (x0 + (c as f32) * col_w + (col_w - dot_w) * 0.5).round();
            let dy = (y0 + (r as f32) * row_h + (row_h - dot_h) * 0.5).round();
            quad_rect(dx, dy, (dx + dot_w).min(x1), (dy + dot_h).min(y1), color, window);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_powerline(
    ch: char,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    t_light: f32,
    color: Hsla,
    window: &mut Window,
) {
    let ym = (y0 + y1) * 0.5;
    let h = y1 - y0;
    // Cubic Bezier kappa (~0.55228) for clean half-pill rounded Powerline caps.
    let ky = (h * 0.5) * 0.5523;
    let kx = (x1 - x0) * 0.5523;
    match ch {
        //  right-pointing solid triangle
        '\u{E0B0}' => {
            let mut pb = PathBuilder::fill();
            pb.move_to(point(px(x0), px(y0)));
            pb.line_to(point(px(x1), px(ym)));
            pb.line_to(point(px(x0), px(y1)));
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  right-pointing thin chevron
        '\u{E0B1}' => {
            let mut pb = PathBuilder::stroke(px(t_light));
            pb.move_to(point(px(x0), px(y0)));
            pb.line_to(point(px(x1), px(ym)));
            pb.line_to(point(px(x0), px(y1)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  left-pointing solid triangle
        '\u{E0B2}' => {
            let mut pb = PathBuilder::fill();
            pb.move_to(point(px(x1), px(y0)));
            pb.line_to(point(px(x0), px(ym)));
            pb.line_to(point(px(x1), px(y1)));
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  left-pointing thin chevron
        '\u{E0B3}' => {
            let mut pb = PathBuilder::stroke(px(t_light));
            pb.move_to(point(px(x1), px(y0)));
            pb.line_to(point(px(x0), px(ym)));
            pb.line_to(point(px(x1), px(y1)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  right-pointing filled half-circle cap
        '\u{E0B4}' => {
            let mut pb = PathBuilder::fill();
            pb.move_to(point(px(x0), px(y0)));
            pb.cubic_bezier_to(
                point(px(x1), px(ym)),
                point(px(x0 + kx), px(y0)),
                point(px(x1), px(ym - ky)),
            );
            pb.cubic_bezier_to(
                point(px(x0), px(y1)),
                point(px(x1), px(ym + ky)),
                point(px(x0 + kx), px(y1)),
            );
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  right-pointing thin half-circle arc
        '\u{E0B5}' => {
            let mut pb = PathBuilder::stroke(px(t_light));
            pb.move_to(point(px(x0), px(y0)));
            pb.cubic_bezier_to(
                point(px(x1), px(ym)),
                point(px(x0 + kx), px(y0)),
                point(px(x1), px(ym - ky)),
            );
            pb.cubic_bezier_to(
                point(px(x0), px(y1)),
                point(px(x1), px(ym + ky)),
                point(px(x0 + kx), px(y1)),
            );
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  left-pointing filled half-circle cap
        '\u{E0B6}' => {
            let mut pb = PathBuilder::fill();
            pb.move_to(point(px(x1), px(y0)));
            pb.cubic_bezier_to(
                point(px(x0), px(ym)),
                point(px(x1 - kx), px(y0)),
                point(px(x0), px(ym - ky)),
            );
            pb.cubic_bezier_to(
                point(px(x1), px(y1)),
                point(px(x0), px(ym + ky)),
                point(px(x1 - kx), px(y1)),
            );
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  left-pointing thin half-circle arc
        '\u{E0B7}' => {
            let mut pb = PathBuilder::stroke(px(t_light));
            pb.move_to(point(px(x1), px(y0)));
            pb.cubic_bezier_to(
                point(px(x0), px(ym)),
                point(px(x1 - kx), px(y0)),
                point(px(x0), px(ym - ky)),
            );
            pb.cubic_bezier_to(
                point(px(x1), px(y1)),
                point(px(x0), px(ym + ky)),
                point(px(x1 - kx), px(y1)),
            );
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  lower-left filled diagonal triangle
        '\u{E0B8}' => {
            let mut pb = PathBuilder::fill();
            pb.move_to(point(px(x0), px(y0)));
            pb.line_to(point(px(x1), px(y1)));
            pb.line_to(point(px(x0), px(y1)));
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  /  backslash diagonal separator line
        '\u{E0B9}' | '\u{E0BF}' => {
            let mut pb = PathBuilder::stroke(px(t_light));
            pb.move_to(point(px(x0), px(y0)));
            pb.line_to(point(px(x1), px(y1)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  lower-right filled diagonal triangle
        '\u{E0BA}' => {
            let mut pb = PathBuilder::fill();
            pb.move_to(point(px(x1), px(y0)));
            pb.line_to(point(px(x1), px(y1)));
            pb.line_to(point(px(x0), px(y1)));
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  /  slash diagonal separator line
        '\u{E0BB}' | '\u{E0BD}' => {
            let mut pb = PathBuilder::stroke(px(t_light));
            pb.move_to(point(px(x1), px(y0)));
            pb.line_to(point(px(x0), px(y1)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  upper-left filled diagonal triangle
        '\u{E0BC}' => {
            let mut pb = PathBuilder::fill();
            pb.move_to(point(px(x0), px(y0)));
            pb.line_to(point(px(x1), px(y0)));
            pb.line_to(point(px(x0), px(y1)));
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        //  upper-right filled diagonal triangle
        '\u{E0BE}' => {
            let mut pb = PathBuilder::fill();
            pb.move_to(point(px(x0), px(y0)));
            pb.line_to(point(px(x1), px(y0)));
            pb.line_to(point(px(x1), px(y1)));
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, color);
            }
        }
        _ => {}
    }
}

/// Complete `(up, right, down, left)` edge-weight table for all straight & mixed Unicode Box Drawing
/// codepoints in `U+2500..=U+257F`.
fn box_edges(ch: char) -> Option<(Edge, Edge, Edge, Edge)> {
    use Edge::{Double as D, Heavy as H, Light as L, None as N};
    let edges = match ch {
        '\u{2500}' => (N, L, N, L), // ─
        '\u{2501}' => (N, H, N, H), // ━
        '\u{2502}' => (L, N, L, N), // │
        '\u{2503}' => (H, N, H, N), // ┃
        '\u{250C}' => (N, L, L, N), // ┌
        '\u{250D}' => (N, H, L, N), // ┍
        '\u{250E}' => (N, L, H, N), // ┎
        '\u{250F}' => (N, H, H, N), // ┏
        '\u{2510}' => (N, N, L, L), // ┐
        '\u{2511}' => (N, N, L, H), // ┑
        '\u{2512}' => (N, N, H, L), // ┒
        '\u{2513}' => (N, N, H, H), // ┓
        '\u{2514}' => (L, L, N, N), // └
        '\u{2515}' => (L, H, N, N), // ┕
        '\u{2516}' => (H, L, N, N), // ┖
        '\u{2517}' => (H, H, N, N), // ┗
        '\u{2518}' => (L, N, N, L), // ┘
        '\u{2519}' => (L, N, N, H), // ┙
        '\u{251A}' => (H, N, N, L), // ┚
        '\u{251B}' => (H, N, N, H), // ┛
        '\u{251C}' => (L, L, L, N), // ├
        '\u{251D}' => (L, H, L, N), // ┝
        '\u{251E}' => (H, L, L, N), // ┞
        '\u{251F}' => (L, L, H, N), // ┟
        '\u{2520}' => (H, L, H, N), // ┠
        '\u{2521}' => (H, H, L, N), // ┡
        '\u{2522}' => (L, H, H, N), // ┢
        '\u{2523}' => (H, H, H, N), // ┣
        '\u{2524}' => (L, N, L, L), // ┤
        '\u{2525}' => (L, N, L, H), // ┥
        '\u{2526}' => (H, N, L, L), // ┦
        '\u{2527}' => (L, N, H, L), // ┧
        '\u{2528}' => (H, N, H, L), // ┨
        '\u{2529}' => (H, N, L, H), // ┩
        '\u{252A}' => (L, N, H, H), // ┪
        '\u{252B}' => (H, N, H, H), // ┫
        '\u{252C}' => (N, L, L, L), // ┬
        '\u{252D}' => (N, L, L, H), // ┭
        '\u{252E}' => (N, H, L, L), // ┮
        '\u{252F}' => (N, H, L, H), // ┯
        '\u{2530}' => (N, L, H, L), // ┰
        '\u{2531}' => (N, L, H, H), // ┱
        '\u{2532}' => (N, H, H, L), // ┲
        '\u{2533}' => (N, H, H, H), // ┳
        '\u{2534}' => (L, L, N, L), // ┴
        '\u{2535}' => (L, L, N, H), // ┵
        '\u{2536}' => (L, H, N, L), // ┶
        '\u{2537}' => (L, H, N, H), // ┷
        '\u{2538}' => (H, L, N, L), // ┸
        '\u{2539}' => (H, L, N, H), // ┹
        '\u{253A}' => (H, H, N, L), // ┺
        '\u{253B}' => (H, H, N, H), // ┻
        '\u{253C}' => (L, L, L, L), // ┼
        '\u{253D}' => (L, L, L, H), // ┽
        '\u{253E}' => (L, H, L, L), // ┾
        '\u{253F}' => (L, H, L, H), // ┿
        '\u{2540}' => (H, L, L, L), // ╀
        '\u{2541}' => (L, L, H, L), // ╁
        '\u{2542}' => (H, L, H, L), // ╂
        '\u{2543}' => (H, L, L, H), // ╃
        '\u{2544}' => (H, H, L, L), // ╄
        '\u{2545}' => (L, L, H, H), // ╅
        '\u{2546}' => (L, H, H, L), // ╆
        '\u{2547}' => (H, H, L, H), // ╇
        '\u{2548}' => (L, H, H, H), // ╈
        '\u{2549}' => (H, L, H, H), // ╉
        '\u{254A}' => (H, H, H, L), // ╊
        '\u{254B}' => (H, H, H, H), // ╋
        '\u{2550}' => (N, D, N, D), // ═
        '\u{2551}' => (D, N, D, N), // ║
        '\u{2552}' => (N, D, L, N), // ╒
        '\u{2553}' => (N, L, D, N), // ╓
        '\u{2554}' => (N, D, D, N), // ╔
        '\u{2555}' => (N, N, L, D), // ╕
        '\u{2556}' => (N, N, D, L), // ╖
        '\u{2557}' => (N, N, D, D), // ╗
        '\u{2558}' => (L, D, N, N), // ╘
        '\u{2559}' => (D, L, N, N), // ╙
        '\u{255A}' => (D, D, N, N), // ╚
        '\u{255B}' => (L, N, N, D), // ╛
        '\u{255C}' => (D, N, N, L), // ╜
        '\u{255D}' => (D, N, N, D), // ╝
        '\u{255E}' => (L, D, L, N), // ╞
        '\u{255F}' => (D, L, D, N), // ╟
        '\u{2560}' => (D, D, D, N), // ╠
        '\u{2561}' => (L, N, L, D), // ╡
        '\u{2562}' => (D, N, D, L), // ╢
        '\u{2563}' => (D, N, D, D), // ╣
        '\u{2564}' => (N, D, L, D), // ╤
        '\u{2565}' => (N, L, D, L), // ╥
        '\u{2566}' => (N, D, D, D), // ╦
        '\u{2567}' => (L, D, N, D), // ╧
        '\u{2568}' => (D, L, N, L), // ╨
        '\u{2569}' => (D, D, N, D), // ╩
        '\u{256A}' => (L, D, L, D), // ╪
        '\u{256B}' => (D, L, D, L), // ╫
        '\u{256C}' => (D, D, D, D), // ╬
        '\u{2574}' => (N, N, N, L), // ╴
        '\u{2575}' => (L, N, N, N), // ╵
        '\u{2576}' => (N, L, N, N), // ╶
        '\u{2577}' => (N, N, L, N), // ╷
        '\u{2578}' => (N, N, N, H), // ╸
        '\u{2579}' => (H, N, N, N), // ╹
        '\u{257A}' => (N, H, N, N), // ╺
        '\u{257B}' => (N, N, H, N), // ╻
        '\u{257C}' => (N, H, N, L), // ╼
        '\u{257D}' => (L, N, H, N), // ╽
        '\u{257E}' => (N, L, N, H), // ╾
        '\u{257F}' => (H, N, L, N), // ╿
        _ => return None,
    };
    Some(edges)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_every_box_drawing_block_braille_and_powerline_codepoint() {
        for cp in 0x2500u32..=0x257F {
            let ch = char::from_u32(cp).unwrap();
            assert!(is_geometric_glyph(ch), "missing U+{cp:04X}");
            let is_special = matches!(
                ch,
                '\u{2504}'..='\u{250B}'
                    | '\u{254C}'..='\u{254F}'
                    | '\u{256D}'..='\u{2573}'
            );
            assert!(
                is_special || box_edges(ch).is_some(),
                "box drawing U+{cp:04X} ({ch}) has neither special handler nor edge table entry"
            );
        }
        for cp in 0xE0B0u32..=0xE0BF {
            let ch = char::from_u32(cp).unwrap();
            assert!(is_geometric_glyph(ch), "missing Powerline U+{cp:04X}");
        }
        for ch in ['\u{23B8}', '\u{23B9}', '\u{2588}', '\u{258F}', '\u{2595}', '\u{28FF}'] {
            assert!(is_geometric_glyph(ch));
        }
        assert!(!is_geometric_glyph('A'));
        assert!(!is_geometric_glyph('\u{E7A8}')); // Rust devicon stays in Symbols Nerd Font Mono!
    }
}
