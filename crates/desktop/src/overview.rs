//! Smooth Zoom-Out Overview Canvas (replaces modal overlay completely).
//!
//! Driven by a critically damped spring (`zoom: 0.0 -> 1.0`), the workspace
//! smoothly pulls back on the same monochrome canvas to reveal every Locus
//! stacked vertically, with proportional miniature Main panels on the left 2/3,
//! miniature live Sidebar chains on the right 1/3, and direct drag-and-drop
//! onto any Locus Main stage, any Locus Sidebar, or `+ New Locus`.

use gpui::{
    AnyElement, Context, FontWeight, Half, Pixels, Point, Render, SharedString, Window, div,
    prelude::*, px, size,
};
use superapp_core::{Brick, DropDestination, LocusId, PanelId, ShellState};

use crate::theme::Theme;

/// Drag payload for Overview drag-and-drop: carries panel + all descendants,
/// severing its parent link cleanly.
#[derive(Clone, Debug)]
pub struct DragPanelSubtree {
    pub panel_id: PanelId,
    pub title: String,
    pub child_count: usize,
    pub position: Point<Pixels>,
}

impl DragPanelSubtree {
    fn at(mut self, position: Point<Pixels>) -> Self {
        self.position = position;
        self
    }
}

impl Render for DragPanelSubtree {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::monochrome();
        let card_size = size(px(210.0), px(48.0));
        let sub = if self.child_count > 0 {
            format!("+{} child · detach parent", self.child_count)
        } else {
            "detach parent".into()
        };

        div()
            .pl(self.position.x - card_size.width.half())
            .pt(self.position.y - card_size.height.half())
            .child(
                div()
                    .w(card_size.width)
                    .h(card_size.height)
                    .px(px(12.0))
                    .rounded(px(8.0))
                    .bg(theme.panel_focused_bg)
                    .border_1()
                    .border_color(theme.border_focused)
                    .shadow(theme.overlay_shadow())
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(1.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.ink)
                            .truncate()
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(theme.ink_muted)
                            .child(sub),
                    ),
            )
    }
}

#[derive(Clone, Debug)]
pub enum OverviewEvent {
    FocusPanel(PanelId),
    SwitchLocus(LocusId),
    DropPanel {
        panel_id: PanelId,
        dest: DropDestination,
    },
}

/// Renders the smooth zoomed-out canvas interpolated by `zoom` (`0.0..=1.0`).
pub fn render_zoom_overview<F>(
    state: &ShellState,
    zoom: f32,
    viewport_width: f32,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(OverviewEvent, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let t = zoom.clamp(0.0, 1.0);
    // Smooth zoom-out interpolation: padding grows and card height scales cleanly.
    let pad_x = 16.0 + 36.0 * t;
    let pad_y = 14.0 + 18.0 * t;
    let row_height = 520.0 - 290.0 * t; // smoothly compresses from full stage height to crisp ~230px locus lane
    let lane_gap = 8.0 + 14.0 * t;
    let available_w = (viewport_width - pad_x * 2.0).max(600.0);
    let main_w = (available_w * 0.68).floor();
    let sidebar_w = (available_w - main_w - 14.0).max(180.0);

    let new_locus_cb = on_event.clone();

    div()
        .id("zoom-overview-canvas")
        .size_full()
        .bg(theme.canvas)
        .overflow_y_scroll()
        .px(px(pad_x))
        .py(px(pad_y))
        .opacity((0.25 + 0.75 * t).clamp(0.0, 1.0))
        .flex()
        .flex_col()
        .gap(px(lane_gap))
        // Every Locus rendered as a proportional scaled workspace strip
        .children(state.loci.iter().enumerate().map(|(l_idx, locus)| {
            let is_active = l_idx == state.active_locus;
            let locus_id = locus.id;
            let main_drop_cb = on_event.clone();
            let sb_drop_cb = on_event.clone();
            let locus_click_cb = on_event.clone();

            let main_total_units: f32 = locus
                .main
                .panels
                .iter()
                .map(|pid| {
                    state
                        .panels
                        .get(pid)
                        .map(|p| p.max_width.units() as f32)
                        .unwrap_or(5.0)
                })
                .sum::<f32>()
                .max(12.0);

            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                // Locus typographic header row
                .child(
                    div()
                        .id(SharedString::from(format!("ov-l-hdr-{}", locus_id.0)))
                        .flex()
                        .flex_row()
                        .items_baseline()
                        .justify_between()
                        .cursor_pointer()
                        .on_click(move |_, window, cx| {
                            locus_click_cb(OverviewEvent::SwitchLocus(locus_id), window, cx);
                        })
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_baseline()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(22.0))
                                        .font_weight(if is_active {
                                            FontWeight::NORMAL
                                        } else {
                                            FontWeight::LIGHT
                                        })
                                        .text_color(if is_active {
                                            theme.ink
                                        } else {
                                            theme.ink_muted
                                        })
                                        .child(locus.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(theme.ink_muted)
                                        .child(format!(
                                            "⌘{} · {} main · {} sidebar",
                                            l_idx + 1,
                                            locus.main.len(),
                                            locus.sidebar.len()
                                        )),
                                ),
                        ),
                )
                // Scaled Locus spatial frame: Left 2/3 Main Stage + Right 1/3 Sidebar
                .child(
                    div()
                        .h(px(row_height))
                        .w_full()
                        .flex()
                        .flex_row()
                        .gap(px(14.0))
                        // Left 2/3: Main Linear Hierarchy Drop Lane
                        .child(
                            div()
                                .id(SharedString::from(format!("ov-main-{}", locus_id.0)))
                                .w(px(main_w))
                                .h_full()
                                .p(px(10.0))
                                .rounded(px(12.0))
                                .bg(theme.inset_bg)
                                .border_1()
                                .border_color(if is_active {
                                    theme.border_focused
                                } else {
                                    theme.border
                                })
                                .drag_over::<DragPanelSubtree>(|s, _, _, _| {
                                    s.bg(gpui::rgb(0xe5e5e5)).border_color(gpui::rgb(0x111111))
                                })
                                .on_drop(move |drag: &DragPanelSubtree, window, cx| {
                                    main_drop_cb(
                                        OverviewEvent::DropPanel {
                                            panel_id: drag.panel_id,
                                            dest: DropDestination::LocusMain(locus_id),
                                        },
                                        window,
                                        cx,
                                    );
                                })
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .overflow_hidden()
                                .children(locus.main.panels.iter().enumerate().map(|(p_idx, &pid)| {
                                    let units = state
                                        .panels
                                        .get(&pid)
                                        .map(|p| p.max_width.units() as f32)
                                        .unwrap_or(5.0);
                                    let inner_w = (main_w - 20.0 - 8.0 * locus.main.panels.len().saturating_sub(1) as f32).max(160.0);
                                    let card_w = (inner_w * (units / main_total_units)).max(110.0);
                                    let child_count = locus.main.panels.len().saturating_sub(p_idx + 1);
                                    let is_focus = is_active && p_idx == locus.main.focused_index;
                                    let is_prev = locus.main.preview_index() == Some(p_idx);

                                    render_mini_panel_card(
                                        state,
                                        pid,
                                        card_w,
                                        child_count,
                                        is_focus,
                                        is_prev,
                                        theme,
                                        on_event.clone(),
                                    )
                                })),
                        )
                        // Right 1/3: Sidebar Hierarchies Drop Lane
                        .child(
                            div()
                                .id(SharedString::from(format!("ov-sb-{}", locus_id.0)))
                                .w(px(sidebar_w))
                                .h_full()
                                .p(px(10.0))
                                .rounded(px(12.0))
                                .bg(theme.sidebar_bg)
                                .border_1()
                                .border_color(theme.border)
                                .drag_over::<DragPanelSubtree>(|s, _, _, _| {
                                    s.bg(gpui::rgb(0xdddddd)).border_color(gpui::rgb(0x111111))
                                })
                                .on_drop(move |drag: &DragPanelSubtree, window, cx| {
                                    sb_drop_cb(
                                        OverviewEvent::DropPanel {
                                            panel_id: drag.panel_id,
                                            dest: DropDestination::LocusSidebar(locus_id),
                                        },
                                        window,
                                        cx,
                                    );
                                })
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.ink_muted)
                                        .child(format!("SIDEBAR ({})", locus.sidebar.len())),
                                )
                                .children(locus.sidebar.iter().enumerate().map(|(s_idx, sh)| {
                                    let is_act_sb = s_idx == locus.active_sidebar;
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .px(px(8.0))
                                        .py(px(6.0))
                                        .rounded(px(7.0))
                                        .bg(if is_act_sb {
                                            theme.panel_focused_bg
                                        } else {
                                            theme.panel_bg
                                        })
                                        .border_1()
                                        .border_color(if is_act_sb {
                                            theme.border_focused
                                        } else {
                                            theme.border_subtle
                                        })
                                        .overflow_hidden()
                                        .children(sh.panels.iter().enumerate().map(|(pi, &pid)| {
                                            let title = state.panel_title(pid);
                                            let ccount = sh.panels.len().saturating_sub(pi + 1);
                                            let click_cb = on_event.clone();
                                            let drag = DragPanelSubtree {
                                                panel_id: pid,
                                                title: title.clone(),
                                                child_count: ccount,
                                                position: Point::default(),
                                            };
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(4.0))
                                                .when(pi > 0, |d| {
                                                    d.child(
                                                        div()
                                                            .text_size(px(10.0))
                                                            .text_color(theme.ink_muted)
                                                            .child("›"),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "ov-sbn-{}",
                                                            pid.0
                                                        )))
                                                        .px(px(6.0))
                                                        .py(px(2.0))
                                                        .rounded(px(4.0))
                                                        .bg(if pi == sh.focused_index && is_act_sb {
                                                            theme.cursor_bg
                                                        } else {
                                                            gpui::transparent_black()
                                                        })
                                                        .cursor_grab()
                                                        .hover(|s| s.bg(theme.hover_bg))
                                                        .on_drag(drag, |info, pos, _, cx| {
                                                            cx.new(|_| info.clone().at(pos))
                                                        })
                                                        .on_click(move |_, window, cx| {
                                                            click_cb(
                                                                OverviewEvent::FocusPanel(pid),
                                                                window,
                                                                cx,
                                                            );
                                                        })
                                                        .max_w(px(110.0))
                                                        .truncate()
                                                        .text_size(px(11.0))
                                                        .font_weight(if pi == sh.focused_index {
                                                            FontWeight::MEDIUM
                                                        } else {
                                                            FontWeight::NORMAL
                                                        })
                                                        .text_color(theme.ink)
                                                        .child(title),
                                                )
                                        }))
                                })),
                        ),
                )
        }))
        // Bottom Drop Strip: Extract Panel (+ children) into New Locus
        .child(
            div()
                .id("ov-new-locus-lane")
                .h(px(64.0))
                .w_full()
                .rounded(px(12.0))
                .border_1()
                .border_dashed()
                .border_color(theme.border_preview)
                .bg(theme.inset_bg)
                .drag_over::<DragPanelSubtree>(|s, _, _, _| {
                    s.bg(gpui::rgb(0xe2e2e2)).border_color(gpui::rgb(0x111111))
                })
                .on_drop(move |drag: &DragPanelSubtree, window, cx| {
                    new_locus_cb(
                        OverviewEvent::DropPanel {
                            panel_id: drag.panel_id,
                            dest: DropDestination::NewLocus,
                        },
                        window,
                        cx,
                    );
                })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .font_weight(FontWeight::LIGHT)
                .text_color(theme.ink_secondary)
                .child("+ drop any panel here to extract into a new locus"),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_mini_panel_card<F>(
    state: &ShellState,
    panel_id: PanelId,
    width: f32,
    child_count: usize,
    is_focus: bool,
    is_preview: bool,
    theme: &Theme,
    on_event: F,
) -> AnyElement
where
    F: Fn(OverviewEvent, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let view = state.panel_view(panel_id);
    let title = view
        .as_ref()
        .map(|v| v.title.clone())
        .unwrap_or_else(|| "panel".into());
    let eyebrow = view
        .as_ref()
        .map(|v| v.eyebrow.clone())
        .unwrap_or_default();

    // Extract a few real miniature content lines from the panel's document
    let preview_lines: Vec<String> = view
        .as_ref()
        .map(|v| {
            let mut lines = Vec::new();
            for brick in &v.document.bricks {
                match brick {
                    Brick::ListView(vm) => {
                        for r in vm.rows.iter().take(4) {
                            lines.push(r.title.clone());
                        }
                    }
                    Brick::Feed(entries) => {
                        for e in entries.iter().take(3) {
                            lines.push(format!("{}: {}", e.author, e.body));
                        }
                    }
                    Brick::Editor { content, .. } => {
                        for l in content.lines().filter(|l| !l.trim().is_empty()).take(4) {
                            lines.push(l.to_string());
                        }
                    }
                    Brick::Text(runs) => {
                        for r in runs.iter().take(3) {
                            lines.push(r.content.clone());
                        }
                    }
                    Brick::Meta(entries) => {
                        for m in entries.iter().take(2) {
                            lines.push(format!("{} {}", m.key, m.value));
                        }
                    }
                    Brick::Header { .. } => {}
                }
                if lines.len() >= 4 {
                    break;
                }
            }
            lines.into_iter().take(4).collect()
        })
        .unwrap_or_default();

    let drag = DragPanelSubtree {
        panel_id,
        title: title.clone(),
        child_count,
        position: Point::default(),
    };

    div()
        .id(SharedString::from(format!("ov-mp-{}", panel_id.0)))
        .w(px(width))
        .h_full()
        .p(px(12.0))
        .rounded(px(9.0))
        .bg(if is_focus || is_preview {
            theme.panel_focused_bg
        } else {
            theme.panel_bg
        })
        .border_1()
        .border_color(if is_focus {
            theme.border_focused
        } else if is_preview {
            theme.border_preview
        } else {
            theme.border
        })
        .cursor_grab()
        .hover(|s| s.border_color(theme.border_focused))
        .on_drag(drag, |info, pos, _, cx| cx.new(|_| info.clone().at(pos)))
        .on_click(move |_, window, cx| {
            on_event(OverviewEvent::FocusPanel(panel_id), window, cx);
        })
        .flex()
        .flex_col()
        .gap(px(5.0))
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(8.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ink_muted)
                        .child(eyebrow),
                )
                .when(is_preview, |d| {
                    d.child(
                        div()
                            .text_size(px(8.5))
                            .text_color(theme.ink_muted)
                            .child("PREVIEW"),
                    )
                }),
        )
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::LIGHT)
                .text_color(theme.ink)
                .truncate()
                .child(title),
        )
        .child(
            div()
                .mt(px(4.0))
                .flex()
                .flex_col()
                .gap(px(3.5))
                .children(preview_lines.into_iter().map(|line| {
                    div()
                        .truncate()
                        .text_size(px(10.0))
                        .text_color(theme.ink_secondary)
                        .child(line)
                })),
        )
        .into_any_element()
}
