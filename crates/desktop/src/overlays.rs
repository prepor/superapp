//! Interactive overlays for Superapp v2:
//! - Overview Mode (with full GPUI drag-and-drop across Loci, Sidebars, and New Locus)
//! - Launcher (open in new Locus, open in sidebar, or move existing panel to sidebar)
//! - Panel Context Inspector (identity, parent/child, SQL queries, actions, Markdown copy)
//! - Dedicated Navigational History Browser

use gpui::{
    AnyElement, Context, FontWeight, Half, Pixels, Point, Render, SharedString, Window, div,
    prelude::*, px, relative, size,
};
use superapp_core::{
    DropDestination, HierarchyId, LocusId, PanelId, PanelKey, ShellState, Tone,
};

use crate::selectable::{SelectableText, SharedSelection};
use crate::theme::{FONT_MONO, Theme};

/// Drag payload for Overview drag-and-drop. Dragging any panel always moves
/// that panel together with its child hierarchy and severs its parent link.
#[derive(Clone, Debug)]
pub struct DragPanelSubtree {
    pub panel_id: PanelId,
    pub title: String,
    pub child_count: usize,
    pub dark: bool,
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
        let theme = Theme::for_mode(self.dark);
        let card_size = size(px(230.0), px(54.0));
        let subtitle = if self.child_count > 0 {
            format!(
                "+ {} child{} · parent link severed",
                self.child_count,
                if self.child_count == 1 { "" } else { "ren" }
            )
        } else {
            "Single panel · parent link severed".into()
        };

        div()
            .pl(self.position.x - card_size.width.half())
            .pt(self.position.y - card_size.height.half())
            .child(
                div()
                    .w(card_size.width)
                    .h(card_size.height)
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(10.0))
                    .bg(theme.overlay_bg)
                    .border_2()
                    .border_color(theme.accent_primary)
                    .shadow(theme.overlay_shadow())
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink)
                            .truncate()
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.accent_primary)
                            .child(subtitle),
                    ),
            )
    }
}

#[derive(Clone, Debug)]
pub enum OverlayAction {
    Close,
    // Overview actions
    ActivateLocusHierarchy {
        locus_id: LocusId,
        hierarchy_id: HierarchyId,
        focus_panel: Option<PanelId>,
    },
    DropPanel {
        panel_id: PanelId,
        dest: DropDestination,
    },
    // Launcher actions
    LaunchNewLocus(PanelKey),
    LaunchSidebar {
        key: PanelKey,
        activate: bool,
    },
    SwitchExisting(PanelId),
    MoveExistingToSidebar(PanelId),
    ExtractExistingToLocus(PanelId),
    // Context actions
    CopyContextMarkdown,
    // History actions
    JumpHistory(usize),
    HistoryBack,
    HistoryForward,
}

pub fn render_overview<F>(
    state: &ShellState,
    theme: &Theme,
    on_action: F,
) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let close_cb = on_action.clone();
    let new_locus_cb = on_action.clone();

    div()
        .id("overview-scrim")
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .flex()
        .items_center()
        .justify_center()
        .p(px(28.0))
        .on_click(move |_, window, cx| close_cb(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("overview-sheet")
                .w_full()
                .h_full()
                .max_w(px(1280.0))
                .max_h(px(780.0))
                .rounded(px(18.0))
                .bg(theme.overlay_bg)
                .border_1()
                .border_color(theme.border)
                .shadow(theme.overlay_shadow())
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_click(|_, _, _| {}) // stop backdrop close
                // Header
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_end()
                        .justify_between()
                        .px(px(28.0))
                        .pt(px(22.0))
                        .pb(px(16.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.accent_primary)
                                        .child("OVERVIEW · SPATIAL DRAG & DROP"),
                                )
                                .child(
                                    div()
                                        .text_size(px(30.0))
                                        .font_weight(FontWeight::LIGHT)
                                        .text_color(theme.ink)
                                        .child("loci & hierarchies"),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(theme.ink_secondary)
                                        .child("Drag any panel to a Locus stage, a Locus sidebar, or New Locus — child chains move together and lose their parent link."),
                                ),
                        )
                        .child({
                            let cb = on_action.clone();
                            div()
                                .id("overview-close-btn")
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(theme.inset_bg)
                                .border_1()
                                .border_color(theme.border)
                                .text_size(px(12.0))
                                .text_color(theme.ink_secondary)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.card_hover_bg))
                                .on_click(move |_, window, cx| cb(OverlayAction::Close, window, cx))
                                .child("Done · Esc")
                        }),
                )
                // Body grid of Loci + Extract to New Locus drop target
                .child(
                    div()
                        .id("overview-scroll")
                        .flex_1()
                        .overflow_y_scroll()
                        .p(px(24.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(18.0))
                        .items_start()
                        .children(state.loci.iter().enumerate().map(|(l_idx, locus)| {
                            let is_active_locus = l_idx == state.active_locus;
                            let locus_id = locus.id;
                            let active_h_idx = locus.active_hierarchy;
                            let accent = theme.tone_fg(locus.accent);
                            let stage_drop_cb = on_action.clone();
                            let sidebar_drop_cb = on_action.clone();

                            div()
                                .w(px(380.0))
                                .rounded(px(14.0))
                                .bg(theme.panel_bg)
                                .border_1()
                                .border_color(if is_active_locus { accent } else { theme.border })
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                // Locus card title bar
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .px(px(16.0))
                                        .py(px(12.0))
                                        .bg(if is_active_locus {
                                            theme.tone_soft_bg(locus.accent)
                                        } else {
                                            theme.inset_bg
                                        })
                                        .border_b_1()
                                        .border_color(theme.border_subtle)
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .w(px(8.0))
                                                        .h(px(8.0))
                                                        .rounded_full()
                                                        .bg(accent),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(15.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.ink)
                                                        .child(locus.name.clone()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.ink_muted)
                                                .child(format!(
                                                    "⌘{} · {} chains",
                                                    l_idx + 1,
                                                    locus.hierarchies.len()
                                                )),
                                        ),
                                )
                                // Active Hierarchy Drop Zone
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ov-active-{}", locus_id.0)))
                                        .p(px(14.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(8.0))
                                        .border_b_1()
                                        .border_color(theme.border_subtle)
                                        .drag_over::<DragPanelSubtree>(|s, _, _, _| {
                                            s.bg(gpui::rgba(0x2563eb22))
                                        })
                                        .on_drop(move |drag: &DragPanelSubtree, window, cx| {
                                            stage_drop_cb(
                                                OverlayAction::DropPanel {
                                                    panel_id: drag.panel_id,
                                                    dest: DropDestination::LocusActive(locus_id),
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    div()
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(theme.accent_primary)
                                                        .child("ACTIVE HIERARCHY (DROP TO ACTIVATE)"),
                                                ),
                                        )
                                        .when_some(locus.active(), |this, h| {
                                            this.child(render_draggable_chain(
                                                state,
                                                locus_id,
                                                h.id,
                                                &h.panels,
                                                Some(h.focused_index),
                                                h.preview_index(),
                                                true,
                                                theme,
                                                on_action.clone(),
                                            ))
                                        }),
                                )
                                // Sidebar Hierarchies Drop Zone
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ov-sidebar-{}", locus_id.0)))
                                        .p(px(14.0))
                                        .min_h(px(84.0))
                                        .bg(theme.inset_bg)
                                        .flex()
                                        .flex_col()
                                        .gap(px(8.0))
                                        .drag_over::<DragPanelSubtree>(|s, _, _, _| {
                                            s.bg(gpui::rgba(0xd9770626))
                                        })
                                        .on_drop(move |drag: &DragPanelSubtree, window, cx| {
                                            sidebar_drop_cb(
                                                OverlayAction::DropPanel {
                                                    panel_id: drag.panel_id,
                                                    dest: DropDestination::LocusSidebar(locus_id),
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                        .child(
                                            div()
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.accent_preview)
                                                .child("SIDEBAR SHELF (DROP PANEL + CHILDREN HERE)"),
                                        )
                                        .children(locus.hierarchies.iter().enumerate().filter_map(
                                            |(h_idx, h)| {
                                                if h_idx == active_h_idx {
                                                    return None;
                                                }
                                                Some(render_draggable_chain(
                                                    state,
                                                    locus_id,
                                                    h.id,
                                                    &h.panels,
                                                    None,
                                                    None,
                                                    false,
                                                    theme,
                                                    on_action.clone(),
                                                ))
                                            },
                                        ))
                                        .when(locus.hierarchies.len() <= 1, |this| {
                                            this.child(
                                                div()
                                                    .py(px(8.0))
                                                    .text_size(px(11.5))
                                                    .text_color(theme.ink_muted)
                                                    .child("No parked chains yet — drag any panel here."),
                                            )
                                        }),
                                )
                        }))
                        // Dedicated "+ Extract to New Locus" Drop Card
                        .child(
                            div()
                                .id("ov-new-locus-drop")
                                .w(px(300.0))
                                .min_h(px(196.0))
                                .rounded(px(14.0))
                                .border_2()
                                .border_dashed()
                                .border_color(theme.border_strong)
                                .bg(theme.inset_bg)
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(8.0))
                                .p(px(20.0))
                                .drag_over::<DragPanelSubtree>(|s, _, _, _| {
                                    s.bg(gpui::rgba(0x05966924))
                                        .border_color(gpui::rgb(0x059669))
                                })
                                .on_drop(move |drag: &DragPanelSubtree, window, cx| {
                                    new_locus_cb(
                                        OverlayAction::DropPanel {
                                            panel_id: drag.panel_id,
                                            dest: DropDestination::NewLocus,
                                        },
                                        window,
                                        cx,
                                    );
                                })
                                .child(
                                    div()
                                        .text_size(px(28.0))
                                        .font_weight(FontWeight::LIGHT)
                                        .text_color(theme.accent_positive)
                                        .child("+"),
                                )
                                .child(
                                    div()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.ink)
                                        .child("Extract to New Locus"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme.ink_muted)
                                        .text_center()
                                        .child("Drop any panel here to break its parent link and create a new Locus with its child hierarchy."),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_draggable_chain<F>(
    state: &ShellState,
    locus_id: LocusId,
    hierarchy_id: HierarchyId,
    panels: &[PanelId],
    focused_idx: Option<usize>,
    preview_idx: Option<usize>,
    is_active_chain: bool,
    theme: &Theme,
    on_action: F,
) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let total = panels.len();
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .p(px(8.0))
        .rounded(px(10.0))
        .bg(if is_active_chain {
            theme.panel_focused_bg
        } else {
            theme.card_bg
        })
        .border_1()
        .border_color(theme.border_subtle)
        .children(panels.iter().enumerate().map(|(idx, &pid)| {
            let title = state.panel_title(pid);
            let child_count = total.saturating_sub(idx + 1);
            let is_focus = focused_idx == Some(idx);
            let is_prev = preview_idx == Some(idx);
            let cb = on_action.clone();
            let drag_payload = DragPanelSubtree {
                panel_id: pid,
                title: title.clone(),
                child_count,
                dark: theme.dark,
                position: Point::default(),
            };

            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .when(idx > 0, |this| {
                    this.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.ink_muted)
                            .child("→"),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("ov-node-{}", pid.0)))
                        .px(px(9.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .bg(if is_focus {
                            theme.accent_primary_soft
                        } else if is_prev {
                            theme.accent_preview_soft
                        } else {
                            theme.inset_bg
                        })
                        .border_1()
                        .border_color(if is_focus {
                            theme.accent_primary
                        } else if is_prev {
                            theme.accent_preview
                        } else {
                            theme.border
                        })
                        .cursor_grab()
                        .hover(|s| s.bg(theme.card_hover_bg))
                        .on_drag(drag_payload, |info: &DragPanelSubtree, pos, _, cx| {
                            cx.new(|_| info.clone().at(pos))
                        })
                        .on_click(move |_, window, cx| {
                            cb(
                                OverlayAction::ActivateLocusHierarchy {
                                    locus_id,
                                    hierarchy_id,
                                    focus_panel: Some(pid),
                                },
                                window,
                                cx,
                            );
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .max_w(px(120.0))
                                .truncate()
                                .text_size(px(11.5))
                                .font_weight(if is_focus {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(theme.ink)
                                .child(title),
                        )
                        .when(is_prev, |this| {
                            this.child(
                                div()
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.accent_preview)
                                    .child("PRV"),
                            )
                        }),
                )
        }))
        .into_any_element()
}

pub fn render_launcher<F>(
    state: &ShellState,
    theme: &Theme,
    on_action: F,
) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let results = state.launcher_results();
    let sel = state.launcher_selected.min(results.len().saturating_sub(1));
    let close_cb = on_action.clone();

    div()
        .id("launcher-scrim")
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .flex()
        .items_start()
        .justify_center()
        .pt(px(86.0))
        .on_click(move |_, window, cx| close_cb(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("launcher-sheet")
                .w(px(680.0))
                .max_h(px(540.0))
                .rounded(px(16.0))
                .bg(theme.overlay_bg)
                .border_1()
                .border_color(theme.border)
                .shadow(theme.overlay_shadow())
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_click(|_, _, _| {})
                // Search header
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .px(px(20.0))
                        .py(px(16.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .child(
                            div()
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.accent_primary)
                                .child("LAUNCH PANEL · NEW LOCUS · SIDEBAR · MOVE EXISTING"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(22.0))
                                        .font_weight(FontWeight::LIGHT)
                                        .text_color(if state.launcher_query.is_empty() {
                                            theme.ink_muted
                                        } else {
                                            theme.ink
                                        })
                                        .child(if state.launcher_query.is_empty() {
                                            "Type to launch or relocate any panel...".into()
                                        } else {
                                            format!("{}▏", state.launcher_query)
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.ink_muted)
                                        .child(format!("{} matches", results.len())),
                                ),
                        ),
                )
                // Results list
                .child(
                    div()
                        .id("launcher-list")
                        .flex_1()
                        .overflow_y_scroll()
                        .p(px(10.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(results.into_iter().enumerate().map(|(idx, item)| {
                            let is_sel = idx == sel;
                            let tpl = item.template;
                            let existing = item.existing;
                            let on_primary = on_action.clone();
                            let on_secondary = on_action.clone();
                            let on_tertiary = on_action.clone();

                            div()
                                .id(SharedString::from(format!("launch-row-{}", idx)))
                                .px(px(12.0))
                                .py(px(10.0))
                                .rounded(px(10.0))
                                .bg(if is_sel {
                                    theme.accent_primary_soft
                                } else {
                                    gpui::transparent_black()
                                })
                                .border_1()
                                .border_color(if is_sel {
                                    theme.accent_primary.opacity(0.35)
                                } else {
                                    gpui::transparent_black()
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(1.5))
                                                        .rounded(px(5.0))
                                                        .bg(theme.inset_bg)
                                                        .text_size(px(9.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(theme.ink_muted)
                                                        .child(tpl.kind_label.to_uppercase()),
                                                )
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(px(13.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.ink)
                                                        .child(tpl.title.clone()),
                                                )
                                                .when_some(existing.clone(), |this, ex| {
                                                    this.child(
                                                        div()
                                                            .px(px(6.0))
                                                            .py(px(1.5))
                                                            .rounded_full()
                                                            .bg(theme.accent_positive_soft)
                                                            .text_size(px(9.5))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(theme.accent_positive)
                                                            .child(format!(
                                                                "OPEN IN {}{}",
                                                                ex.locus_name.to_uppercase(),
                                                                if ex.descendant_count > 0 {
                                                                    format!(" (+{})", ex.descendant_count)
                                                                } else {
                                                                    String::new()
                                                                }
                                                            )),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(11.5))
                                                .text_color(theme.ink_secondary)
                                                .child(tpl.subtitle.clone()),
                                        ),
                                )
                                // Action buttons per item
                                .child(if let Some(ex) = existing {
                                    let pid = ex.panel_id;
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .flex_none()
                                        .child(small_pill(
                                            format!("lr-sw-{}", idx),
                                            "Switch ↵",
                                            Tone::Primary,
                                            theme,
                                            move |w, cx| on_primary(OverlayAction::SwitchExisting(pid), w, cx),
                                        ))
                                        .child(small_pill(
                                            format!("lr-sb-{}", idx),
                                            "Move to Sidebar ⌘↵",
                                            Tone::Preview,
                                            theme,
                                            move |w, cx| on_secondary(OverlayAction::MoveExistingToSidebar(pid), w, cx),
                                        ))
                                        .child(small_pill(
                                            format!("lr-ex-{}", idx),
                                            "New Locus ⇧↵",
                                            Tone::Positive,
                                            theme,
                                            move |w, cx| on_tertiary(OverlayAction::ExtractExistingToLocus(pid), w, cx),
                                        ))
                                } else {
                                    let key1 = tpl.key.clone();
                                    let key2 = tpl.key.clone();
                                    let key3 = tpl.key.clone();
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .flex_none()
                                        .child(small_pill(
                                            format!("lr-op-{}", idx),
                                            "Open Here ↵",
                                            Tone::Primary,
                                            theme,
                                            move |w, cx| {
                                                on_primary(
                                                    OverlayAction::LaunchSidebar {
                                                        key: key1.clone(),
                                                        activate: true,
                                                    },
                                                    w,
                                                    cx,
                                                )
                                            },
                                        ))
                                        .child(small_pill(
                                            format!("lr-sb-{}", idx),
                                            "Sidebar ⌥↵",
                                            Tone::Preview,
                                            theme,
                                            move |w, cx| {
                                                on_secondary(
                                                    OverlayAction::LaunchSidebar {
                                                        key: key2.clone(),
                                                        activate: false,
                                                    },
                                                    w,
                                                    cx,
                                                )
                                            },
                                        ))
                                        .child(small_pill(
                                            format!("lr-nl-{}", idx),
                                            "New Locus ⌘↵",
                                            Tone::Positive,
                                            theme,
                                            move |w, cx| {
                                                on_tertiary(
                                                    OverlayAction::LaunchNewLocus(key3.clone()),
                                                    w,
                                                    cx,
                                                )
                                            },
                                        ))
                                })
                        })),
                )
                // Keyboard hint footer
                .child(
                    div()
                        .px(px(18.0))
                        .py(px(10.0))
                        .bg(theme.inset_bg)
                        .border_t_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child("↑/↓ select · ↵ open/switch · ⌘↵ move existing to sidebar or open new locus · ⌥↵ park in sidebar")
                        .child("Esc close"),
                ),
        )
        .into_any_element()
}

pub fn render_context_inspector<F>(
    state: &ShellState,
    theme: &Theme,
    selection: &SharedSelection,
    on_action: F,
) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let close_cb = on_action.clone();
    let copy_cb = on_action.clone();
    let ctx = state.focused_context();

    div()
        .id("ctx-scrim")
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .flex()
        .items_center()
        .justify_center()
        .p(px(32.0))
        .on_click(move |_, window, cx| close_cb(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("ctx-sheet")
                .w(px(740.0))
                .max_h(px(680.0))
                .rounded(px(16.0))
                .bg(theme.overlay_bg)
                .border_1()
                .border_color(theme.border)
                .shadow(theme.overlay_shadow())
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_click(|_, _, _| {})
                .child(
                    div()
                        .px(px(24.0))
                        .py(px(18.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_end()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.accent_primary)
                                        .child("PANEL CONTEXT · PROVENANCE & INTROSPECTION"),
                                )
                                .child(
                                    div()
                                        .text_size(px(26.0))
                                        .font_weight(FontWeight::LIGHT)
                                        .text_color(theme.ink)
                                        .child(
                                            ctx.as_ref()
                                                .map(|c| c.title.clone())
                                                .unwrap_or_else(|| "No Focused Panel".into()),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(small_pill(
                                    "ctx-copy-md".into(),
                                    "Copy Markdown ⌘I",
                                    Tone::Primary,
                                    theme,
                                    move |w, cx| copy_cb(OverlayAction::CopyContextMarkdown, w, cx),
                                ))
                                .child({
                                    let cb = on_action.clone();
                                    small_pill(
                                        "ctx-close".into(),
                                        "Close · Esc",
                                        Tone::Neutral,
                                        theme,
                                        move |w, cx| cb(OverlayAction::Close, w, cx),
                                    )
                                }),
                        ),
                )
                .when_some(ctx, |this, c| {
                    this.child(
                        div()
                            .id("ctx-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .p(px(24.0))
                            .flex()
                            .flex_col()
                            .gap(px(16.0))
                            // Identity & Graph
                            .child(
                                div()
                                    .p(px(14.0))
                                    .rounded(px(12.0))
                                    .bg(theme.inset_bg)
                                    .border_1()
                                    .border_color(theme.border_subtle)
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(ctx_row("IDENTITY", c.key.display(), true, theme, selection))
                                    .child(ctx_row("KIND", c.kind_label.clone(), false, theme, selection))
                                    .child(ctx_row("ABOUT", c.about.clone(), false, theme, selection))
                                    .child(ctx_row("MAX WIDTH", format!("{}/12 units", c.width_units), true, theme, selection))
                                    .child(ctx_row(
                                        "PARENT",
                                        c.parent
                                            .as_ref()
                                            .map(|p| format!("{} ({})", p.title, p.key.display()))
                                            .unwrap_or_else(|| "None (hierarchy root)".into()),
                                        false,
                                        theme,
                                        selection,
                                    ))
                                    .child(ctx_row(
                                        "CHILD",
                                        c.child
                                            .as_ref()
                                            .map(|ch| {
                                                format!(
                                                    "{} ({}){}",
                                                    ch.title,
                                                    ch.key.display(),
                                                    if ch.is_preview { " [IN PREVIEW]" } else { "" }
                                                )
                                            })
                                            .unwrap_or_else(|| "None".into()),
                                        false,
                                        theme,
                                        selection,
                                    )),
                            )
                            // SQL Queries
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.ink_muted)
                                            .child(format!("SQL QUERIES ({})", c.sql_queries.len())),
                                    )
                                    .children(c.sql_queries.iter().enumerate().map(|(i, q)| {
                                        div()
                                            .rounded(px(10.0))
                                            .bg(theme.inset_bg)
                                            .border_1()
                                            .border_color(theme.border)
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .px(px(12.0))
                                                    .py(px(6.0))
                                                    .border_b_1()
                                                    .border_color(theme.border_subtle)
                                                    .flex()
                                                    .flex_row()
                                                    .justify_between()
                                                    .text_size(px(10.5))
                                                    .text_color(theme.ink_muted)
                                                    .child(q.name.clone())
                                                    .child(format!("{} rows", q.rows_returned)),
                                            )
                                            .child(
                                                div()
                                                    .p(px(12.0))
                                                    .font_family(FONT_MONO)
                                                    .text_size(px(12.0))
                                                    .line_height(relative(1.5))
                                                    .text_color(theme.ink)
                                                    .child(SelectableText::new(
                                                        format!("ctx-sql-{}", i),
                                                        q.sql.clone(),
                                                        selection.clone(),
                                                        theme.selection_bg,
                                                    )),
                                            )
                                    })),
                            )
                            // Available Actions
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.ink_muted)
                                            .child(format!("AVAILABLE ACTIONS ({})", c.available_actions.len())),
                                    )
                                    .children(c.available_actions.iter().map(|a| {
                                        div()
                                            .px(px(12.0))
                                            .py(px(8.0))
                                            .rounded(px(8.0))
                                            .bg(theme.inset_bg)
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(10.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(theme.ink)
                                                            .child(a.label.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.5))
                                                            .text_color(theme.ink_secondary)
                                                            .child(a.description.clone()),
                                                    ),
                                            )
                                            .when_some(a.shortcut.clone(), |this, sc| {
                                                this.child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(2.0))
                                                        .rounded(px(5.0))
                                                        .bg(theme.keycap_bg)
                                                        .border_1()
                                                        .border_color(theme.keycap_border)
                                                        .font_family(FONT_MONO)
                                                        .text_size(px(10.5))
                                                        .text_color(theme.ink_secondary)
                                                        .child(sc),
                                                )
                                            })
                                    })),
                            ),
                    )
                }),
        )
        .into_any_element()
}

pub fn render_history_overlay<F>(
    state: &ShellState,
    theme: &Theme,
    on_action: F,
) -> AnyElement
where
    F: Fn(OverlayAction, &mut Window, &mut gpui::App) + Clone + 'static,
{
    let close_cb = on_action.clone();
    let back_cb = on_action.clone();
    let fwd_cb = on_action.clone();
    let entries = state.history.entries();
    let cursor = state.history.cursor();

    div()
        .id("hist-scrim")
        .absolute()
        .inset_0()
        .bg(theme.overlay_scrim)
        .flex()
        .items_center()
        .justify_center()
        .p(px(32.0))
        .on_click(move |_, window, cx| close_cb(OverlayAction::Close, window, cx))
        .child(
            div()
                .id("hist-sheet")
                .w(px(620.0))
                .max_h(px(560.0))
                .rounded(px(16.0))
                .bg(theme.overlay_bg)
                .border_1()
                .border_color(theme.border)
                .shadow(theme.overlay_shadow())
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_click(|_, _, _| {})
                .child(
                    div()
                        .px(px(22.0))
                        .py(px(16.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_end()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.accent_primary)
                                        .child("DEDICATED NAVIGATIONAL HISTORY"),
                                )
                                .child(
                                    div()
                                        .text_size(px(26.0))
                                        .font_weight(FontWeight::LIGHT)
                                        .text_color(theme.ink)
                                        .child("trail"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(small_pill(
                                    "hist-back".into(),
                                    "← Back ⌘[",
                                    Tone::Neutral,
                                    theme,
                                    move |w, cx| back_cb(OverlayAction::HistoryBack, w, cx),
                                ))
                                .child(small_pill(
                                    "hist-fwd".into(),
                                    "Fwd ⌘] →",
                                    Tone::Neutral,
                                    theme,
                                    move |w, cx| fwd_cb(OverlayAction::HistoryForward, w, cx),
                                )),
                        ),
                )
                .child(
                    div()
                        .id("hist-list")
                        .flex_1()
                        .overflow_y_scroll()
                        .p(px(12.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(entries.iter().enumerate().rev().map(|(idx, entry)| {
                            let is_cur = idx == cursor;
                            let is_future = idx > cursor;
                            let cb = on_action.clone();
                            div()
                                .id(SharedString::from(format!("hist-row-{}", idx)))
                                .px(px(12.0))
                                .py(px(9.0))
                                .rounded(px(9.0))
                                .bg(if is_cur {
                                    theme.accent_primary_soft
                                } else {
                                    gpui::transparent_black()
                                })
                                .border_1()
                                .border_color(if is_cur {
                                    theme.accent_primary.opacity(0.4)
                                } else {
                                    gpui::transparent_black()
                                })
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.card_hover_bg))
                                .on_click(move |_, window, cx| {
                                    cb(OverlayAction::JumpHistory(idx), window, cx);
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(9.0))
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            div()
                                                .w(px(7.0))
                                                .h(px(7.0))
                                                .rounded_full()
                                                .bg(if is_cur {
                                                    theme.accent_primary
                                                } else if is_future {
                                                    theme.border_strong
                                                } else {
                                                    theme.ink_muted
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(if is_cur {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if is_future {
                                                    theme.ink_muted
                                                } else {
                                                    theme.ink
                                                })
                                                .truncate()
                                                .child(entry.title.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .flex_none()
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(theme.inset_bg)
                                                .text_size(px(10.0))
                                                .text_color(theme.ink_secondary)
                                                .child(entry.kind.label()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(theme.ink_muted)
                                                .child(entry.locus_name.clone()),
                                        ),
                                )
                        })),
                ),
        )
        .into_any_element()
}

fn ctx_row(
    label: &str,
    value: String,
    mono: bool,
    theme: &Theme,
    selection: &SharedSelection,
) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_baseline()
        .gap(px(12.0))
        .child(
            div()
                .w(px(88.0))
                .flex_none()
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.ink_muted)
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .when(mono, |this| this.font_family(FONT_MONO))
                .text_size(px(12.5))
                .text_color(theme.ink)
                .child(SelectableText::new(
                    format!("ctx-row-{}", label),
                    value,
                    selection.clone(),
                    theme.selection_bg,
                )),
        )
        .into_any_element()
}

fn small_pill(
    id: String,
    label: &'static str,
    tone: Tone,
    theme: &Theme,
    on_click: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .px(px(9.0))
        .py(px(4.5))
        .rounded(px(7.0))
        .bg(theme.tone_soft_bg(tone))
        .border_1()
        .border_color(theme.tone_fg(tone).opacity(0.28))
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.tone_fg(tone))
        .cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
        .into_any_element()
}
