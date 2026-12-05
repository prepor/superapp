//! Right 1/3 Sidebar renderer with spring-animated horizontal (parent <-> child)
//! and vertical (sidebar hierarchy) transitions, plus Overview scaling and DnD targets.

use gpui::{AnyElement, Context, Hsla, Point, SharedString, div, prelude::*, px, size};
use superapp_core::{Brick, DropDestination, LocusId, PanelId};

use crate::overview::DragPanelSubtree;
use crate::render_ui::render_document;
use crate::scaled::ScaledSubtree;
use crate::theme::Theme;

use super::SuperappShell;

impl SuperappShell {
    #[allow(clippy::too_many_arguments)]
    fn render_sidebar_panel_card(
        &self,
        locus_id: LocusId,
        pid: PanelId,
        is_focused: bool,
        interactive: bool,
        is_zoomed: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity().clone();
        let sb_w = (self.last_viewport_width / 3.0).max(320.0);
        let view_opt = self.cached_panel_view(pid);
        let is_terminal = view_opt.as_ref().is_some_and(|view| {
            view.document
                .bricks
                .iter()
                .any(|b| matches!(b, Brick::Terminal(_)))
        });
        let has_list_view = view_opt.as_ref().is_some_and(|view| {
            view.document
                .bricks
                .iter()
                .any(|b| matches!(b, Brick::ListView(_)))
        });
        let body_scrolls = !is_terminal
            && (!has_list_view
                || view_opt
                    .as_ref()
                    .is_some_and(|v| crate::list_widget::panel_has_composite_list(v)));
        let panel_scroll = self.panel_scroll_handle(pid);
        if interactive
            && !has_list_view
            && !is_terminal
            && let Some(ref view) = view_opt
        {
            self.sync_agent_autoscroll(pid, view, &panel_scroll, sb_w);
        }
        let list_scrolls = (interactive && has_list_view)
            .then(|| {
                view_opt
                    .as_ref()
                    .map(|view| self.list_scroll_handles_for_view(pid, view))
            })
            .flatten();
        let terminal_ctx = view_opt
            .as_ref()
            .and_then(|v| self.terminal_render_ctx_for(pid, v, is_zoomed, 11.0, is_focused, cx));
        let media_snapshots = self.media.snapshots_for_panel(pid);
        let doc_elements = view_opt
            .as_ref()
            .map(|view| {
                render_document(
                    pid,
                    view,
                    sb_w,
                    is_focused,
                    false,
                    view.is_editable,
                    self.editing_panel,
                    self.active_form_field.as_ref(),
                    interactive,
                    interactive && self.pointer_hover_enabled,
                    theme,
                    &self.selection,
                    &self.editor_cursor,
                    &self.filter_cursor,
                    &self.form_cursor,
                    &self.calendar_interaction,
                    &self.path_bar_cursor,
                    &self.viewer_cache.borrow(),
                    list_scrolls.as_ref(),
                    Some(&panel_scroll),
                    Some((self.caret_scroll_epoch, &self.caret_scrolled_epoch)),
                    terminal_ctx.as_ref(),
                    (!media_snapshots.is_empty()).then_some(&media_snapshots),
                    self.copied_code_block.as_ref(),
                    move |ev, window, cx| {
                        entity.update(cx, |shell, cx| {
                            shell.handle_block_event(ev, window, cx);
                        });
                    },
                )
            })
            .unwrap_or_default();

        let starts_with_header = view_opt.as_ref().is_some_and(|v| {
            matches!(
                v.document.bricks.first(),
                Some(superapp_core::Brick::Header { .. })
            )
        });
        let ends_with_composer = view_opt.as_ref().is_some_and(|v| {
            matches!(
                v.document.bricks.last(),
                Some(superapp_core::Brick::Composer(_))
            )
        });
        let mut rest_elements = doc_elements;
        let pinned_header = if starts_with_header && !rest_elements.is_empty() {
            Some(rest_elements.remove(0))
        } else {
            None
        };
        let pinned_composer = if ends_with_composer && !rest_elements.is_empty() {
            rest_elements.pop()
        } else {
            None
        };

        let body_el: AnyElement = if pinned_header.is_some() || pinned_composer.is_some() {
            let content_area: AnyElement = if interactive && body_scrolls {
                let mut sc = div()
                    .id(SharedString::from(format!(
                        "sb-body-{}-{}",
                        locus_id.0, pid.0
                    )))
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&panel_scroll)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px(px(20.0))
                            .pt(px(2.0))
                            .pb(px(18.0))
                            .flex()
                            .flex_col()
                            .gap(px(14.0))
                            .children(rest_elements),
                    );
                sc.style().restrict_scroll_to_axis = Some(true);
                sc.into_any_element()
            } else {
                div()
                    .id(SharedString::from(format!(
                        "sb-body-{}-{}",
                        locus_id.0, pid.0
                    )))
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .px(px(20.0))
                    .pt(px(2.0))
                    .pb(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .children(rest_elements)
                    .into_any_element()
            };
            div()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .when_some(pinned_header, |d, hdr| {
                    d.child(
                        div()
                            .flex_none()
                            .w_full()
                            .min_w_0()
                            .px(px(20.0))
                            .pt(px(18.0))
                            .pb(px(10.0))
                            .child(hdr),
                    )
                })
                .child(content_area)
                .when_some(pinned_composer, |d, comp| {
                    d.child(
                        div()
                            .flex_none()
                            .w_full()
                            .min_w_0()
                            .px(px(20.0))
                            .pb(px(14.0))
                            .child(comp),
                    )
                })
                .into_any_element()
        } else {
            div()
                .id(SharedString::from(format!(
                    "sb-body-{}-{}",
                    locus_id.0, pid.0
                )))
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .when(interactive && body_scrolls, |d| {
                    let mut d = d.overflow_y_scroll().track_scroll(&panel_scroll);
                    d.style().restrict_scroll_to_axis = Some(true);
                    d
                })
                .when(!interactive || !body_scrolls, |d| d.overflow_hidden())
                .when(!is_terminal, |d| d.px(px(20.0)).py(px(18.0)).gap(px(14.0)))
                .flex()
                .flex_col()
                .children(rest_elements)
                .into_any_element()
        };

        let accepts_external_drop = interactive
            && matches!(
                self.state.panels.get(&pid).map(|p| &p.state),
                Some(superapp_core::PanelState::MailDraft {
                    sent: false,
                    restore_state: superapp_core::DraftRestoreState::Ready,
                    ..
                }) | Some(superapp_core::PanelState::FilesDir {
                    pick_asker_id: None,
                    ..
                })
            );
        let ext_drop_hl = theme.drop_highlight_bg;
        div()
            .id(SharedString::from(format!(
                "sb-card-{}-{}",
                locus_id.0, pid.0
            )))
            .relative()
            .flex_1()
            .w_full()
            .h_full()
            .min_w_0()
            .min_h_0()
            .rounded(px(12.0))
            .bg(if is_focused {
                theme.panel_focused_bg
            } else {
                theme.panel_bg
            })
            .border_1()
            .border_color(if is_focused {
                theme.border_focused
            } else {
                theme.border
            })
            .when(is_focused || !is_zoomed, |d| {
                d.shadow(theme.panel_shadow(is_focused))
            })
            .when(accepts_external_drop, |d| {
                d.drag_over::<gpui::ExternalPaths>(move |s, _, _, _| s.bg(ext_drop_hl))
                    .on_drop(cx.listener(
                        move |this, paths: &gpui::ExternalPaths, window, cx| {
                            window.focus(&this.focus_handle);
                            this.handle_os_external_drop(pid, paths.paths(), cx);
                        },
                    ))
            })
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(body_el)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sidebar_hierarchy_col(
        &self,
        locus_idx: usize,
        h_idx: usize,
        col_w: f32,
        is_focused_region: bool,
        interactive: bool,
        is_zoomed: bool,
        depth_pos: f32,
        animate_depth: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locus = &self.state.loci[locus_idx];
        let locus_id = locus.id;
        let Some(h) = locus.sidebar.get(h_idx) else {
            return div().flex_1().into_any_element();
        };
        let hid = h.id;
        let depth_len = h.panels.len();
        let depth_idx = h.focused_index.min(depth_len.saturating_sub(1));
        let Some(active_pid) = h.panels.get(depth_idx).copied() else {
            return div().flex_1().into_any_element();
        };
        let left_parent = h
            .parent_of(active_pid)
            .map(|pid| (pid, self.state.panel_title(pid)));
        let right_child = h
            .child_of(active_pid)
            .map(|(cid, _)| (cid, self.state.panel_title(cid)));

        let depth_animating =
            animate_depth && depth_len > 1 && (depth_pos - depth_idx as f32).abs() > 0.003;

        let card_viewport = if depth_animating {
            let max_d = (depth_len - 1) as isize;
            let lo = (depth_pos.floor() as isize).clamp(0, max_d) as usize;
            let hi = (depth_pos.ceil() as isize).clamp(0, max_d) as usize;
            let stride = col_w + 12.0;
            div()
                .relative()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .children((lo..=hi).map(|d_i| {
                    let pid = h.panels[d_i];
                    let x_off = (d_i as f32 - depth_pos) * stride;
                    let card_focused = is_focused_region && d_i == depth_idx;
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(x_off))
                        .w(px(col_w))
                        .flex()
                        .flex_col()
                        .child(self.render_sidebar_panel_card(
                            locus_id,
                            pid,
                            card_focused,
                            interactive && d_i == depth_idx,
                            is_zoomed,
                            theme,
                            cx,
                        ))
                }))
                .into_any_element()
        } else {
            self.render_sidebar_panel_card(
                locus_id,
                active_pid,
                is_focused_region,
                interactive,
                is_zoomed,
                theme,
                cx,
            )
        };

        div()
            .w_full()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .when(depth_len > 1, |col| {
                col.child(
                    div()
                        .h(px(22.0))
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .justify_start()
                                .when_some(left_parent.clone(), |d, (pid, label)| {
                                    d.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "sbl-{}-{}",
                                                locus_id.0, hid.0
                                            )))
                                            .max_w_full()
                                            .px(px(6.0))
                                            .h(px(20.0))
                                            .rounded(px(5.0))
                                            .bg(theme.panel_focused_bg)
                                            .border_1()
                                            .border_color(theme.border)
                                            .flex()
                                            .items_center()
                                            .text_size(px(10.0))
                                            .text_color(theme.ink)
                                            .when(interactive, |b| {
                                                b.cursor_pointer()
                                                    .hover(|s| s.border_color(theme.border_focused))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            window.focus(&this.focus_handle);
                                                            this.state.focus_panel(pid);
                                                            this.notify_state_changed(cx);
                                                        },
                                                    ))
                                            })
                                            .truncate()
                                            .child(format!("‹ {}", label)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(1.0))
                                .children((0..depth_len).map(|i| {
                                    let frac = (1.0 - (i as f32 - depth_pos).abs()).clamp(0.0, 1.0);
                                    let is_cur = i == depth_idx;
                                    let dot_w = 5.0 + 8.0 * frac;
                                    let dot_col = lerp_hsla(theme.border_preview, theme.ink, frac);
                                    div()
                                        .id(SharedString::from(format!(
                                            "sb-depth-{}-{}-{}",
                                            locus_id.0, hid.0, i
                                        )))
                                        .h(px(18.0))
                                        .px(px(3.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(interactive, |d| {
                                            d.cursor_pointer().on_click(cx.listener(
                                                move |this, _, window, cx| {
                                                    window.focus(&this.focus_handle);
                                                    this.editing_panel = None;
                                                    if this.state.focus_sidebar_depth(i) {
                                                        this.notify_state_changed(cx);
                                                    }
                                                },
                                            ))
                                        })
                                        .child(
                                            div()
                                                .w(px(dot_w))
                                                .h(px(5.0))
                                                .rounded_full()
                                                .bg(dot_col)
                                                .when(interactive && !is_cur, |d| {
                                                    d.hover(|s| s.bg(theme.ink_secondary))
                                                }),
                                        )
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .justify_end()
                                .when_some(right_child.clone(), |d, (cid, label)| {
                                    d.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "sbr-{}-{}",
                                                locus_id.0, hid.0
                                            )))
                                            .max_w_full()
                                            .px(px(6.0))
                                            .h(px(20.0))
                                            .rounded(px(5.0))
                                            .bg(theme.panel_focused_bg)
                                            .border_1()
                                            .border_color(theme.border)
                                            .flex()
                                            .items_center()
                                            .text_size(px(10.0))
                                            .text_color(theme.ink)
                                            .when(interactive, |b| {
                                                b.cursor_pointer()
                                                    .hover(|s| s.border_color(theme.border_focused))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            window.focus(&this.focus_handle);
                                                            this.state.focus_panel(cid);
                                                            this.notify_state_changed(cx);
                                                        },
                                                    ))
                                            })
                                            .truncate()
                                            .child(format!("{} ›", label)),
                                    )
                                }),
                        ),
                )
            })
            .child(card_viewport)
            .into_any_element()
    }

    /// Renders the live right 1/3 Sidebar for a Locus at native 1:1 layout,
    /// smoothly GPU-scaled via `ScaledSubtree` during Overview zoom, with
    /// spring-animated horizontal (parent <-> child) and vertical (hierarchy) glides.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_sidebar_live(
        &self,
        locus_idx: usize,
        sidebar_col_width: f32,
        native_sidebar_w: f32,
        stage_h: f32,
        scale: f32,
        force_open: bool,
        is_zoomed: bool,
        overview_mode: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locus = &self.state.loci[locus_idx];
        let locus_id = locus.id;
        let is_active_locus = locus_idx == self.state.active_locus;
        let interactive = !is_zoomed && is_active_locus;
        let drop_hover = theme.drop_zone_hover_bg;

        let Some(info) = self.state.sidebar_view_info_for_locus(locus_idx, force_open) else {
            return div()
                .id(SharedString::from(format!("sb-empty-{}", locus_id.0)))
                .relative()
                .w(px(sidebar_col_width))
                .h_full()
                .flex_none()
                .overflow_hidden()
                .bg(theme.sidebar_bg)
                .border_l_1()
                .border_color(theme.border_preview)
                .when(overview_mode, |d| {
                    d.drag_over::<DragPanelSubtree>(move |s, _, _, _| s.bg(drop_hover))
                        .on_drop(cx.listener(move |this, drag: &DragPanelSubtree, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.relocate_panel(
                                drag.panel_id,
                                DropDestination::LocusSidebar(locus_id),
                            );
                            this.snap_camera_to_active_locus();
                            this.notify_state_changed(cx);
                        }))
                })
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .w(px(if is_zoomed {
                            sidebar_col_width
                        } else {
                            native_sidebar_w
                        }))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child("sidebar"),
                )
                .into_any_element();
        };

        let active_pid = info.active_panel;
        let is_focused = info.is_focused;
        let child_count = info.depth_len.saturating_sub(info.depth_index + 1);
        let active_title = self
            .cached_panel_view(active_pid)
            .as_ref()
            .map(|v| v.title.clone())
            .unwrap_or_else(|| self.state.panel_title(active_pid));

        let has_multi_hierarchies = info.tabs.len() > 1;
        let active_h_idx = locus
            .active_sidebar
            .min(locus.sidebar.len().saturating_sub(1));
        let tab_pos = if interactive {
            self.sidebar_tab_spring
                .value
                .clamp(0.0, locus.sidebar.len().saturating_sub(1) as f32)
        } else {
            active_h_idx as f32
        };
        let depth_pos = if interactive {
            self.sidebar_depth_spring
                .value
                .clamp(0.0, info.depth_len.saturating_sub(1) as f32)
        } else {
            info.depth_index as f32
        };

        let col_w = (native_sidebar_w
            - 12.0
            - if has_multi_hierarchies {
                4.0 + 4.0 + 18.0
            } else {
                12.0
            })
        .max(120.0);
        let col_h = (stage_h - 24.0).max(120.0);

        let tab_animating = interactive
            && locus.sidebar.len() > 1
            && (tab_pos - active_h_idx as f32).abs() > 0.003;

        let main_col_el = if tab_animating {
            let max_h = (locus.sidebar.len() - 1) as isize;
            let lo = (tab_pos.floor() as isize).clamp(0, max_h) as usize;
            let hi = (tab_pos.ceil() as isize).clamp(0, max_h) as usize;
            let v_stride = col_h + 12.0;
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .children((lo..=hi).map(|h_i| {
                    let y_off = (h_i as f32 - tab_pos) * v_stride;
                    let is_act_h = h_i == active_h_idx;
                    let h_depth = locus.sidebar[h_i].focused_index as f32;
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(y_off))
                        .h(px(col_h))
                        .child(self.render_sidebar_hierarchy_col(
                            locus_idx,
                            h_i,
                            col_w,
                            is_focused && is_act_h,
                            interactive && is_act_h,
                            is_zoomed,
                            h_depth,
                            false,
                            theme,
                            cx,
                        ))
                }))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(self.render_sidebar_hierarchy_col(
                    locus_idx,
                    active_h_idx,
                    col_w,
                    is_focused,
                    interactive,
                    is_zoomed,
                    depth_pos,
                    interactive,
                    theme,
                    cx,
                ))
                .into_any_element()
        };

        // Exact native 1:1 sidebar chrome:
        // - Left column: animated hierarchy viewport (horizontal parent<->child + vertical hierarchy glides)
        // - Right rail: smoothly morphing vertical monochrome dots to switch between sidebar hierarchies
        let sidebar_1x1 = div()
            .w(px(native_sidebar_w))
            .h(px(stage_h))
            .bg(theme.sidebar_bg)
            .pl(px(12.0))
            .pr(if has_multi_hierarchies {
                px(4.0)
            } else {
                px(12.0)
            })
            .py(px(12.0))
            .flex()
            .flex_row()
            .gap(px(4.0))
            .child(main_col_el)
            .when(has_multi_hierarchies, |row| {
                row.child(
                    div()
                        .w(px(18.0))
                        .h_full()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(2.0))
                        .children(info.tabs.iter().map(|tab| {
                            let hid = tab.id;
                            let is_act = tab.is_active;
                            let frac = (1.0 - (tab.index as f32 - tab_pos).abs()).clamp(0.0, 1.0);
                            let dot_h = 5.0 + 15.0 * frac;
                            let dot_col = lerp_hsla(theme.border_preview, theme.ink, frac);
                            div()
                                .id(SharedString::from(format!("sbt-{}-{}", locus_id.0, hid.0)))
                                .w(px(18.0))
                                .py(px(4.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(interactive, |d| {
                                    d.cursor_pointer().on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            window.focus(&this.focus_handle);
                                            let now_ms = this.now_ms(cx);
                                            this.state.note_user_interaction(now_ms);
                                            this.editing_panel = None;
                                            this.state.activate_sidebar_hierarchy_id(hid);
                                            this.notify_state_changed(cx);
                                        },
                                    ))
                                })
                                .child(
                                    div()
                                        .w(px(5.0))
                                        .h(px(dot_h))
                                        .rounded_full()
                                        .bg(dot_col)
                                        .when(interactive && !is_act, |d| {
                                            d.hover(|s| s.bg(theme.ink_secondary))
                                        }),
                                )
                        })),
                )
            });

        if is_zoomed {
            let scaled_sb = ScaledSubtree::new(
                sidebar_1x1,
                size(px(native_sidebar_w), px(stage_h)),
                scale,
                scale,
            );
            let mut wrapper = div()
                .id(SharedString::from(format!("rsb-{}", locus_id.0)))
                .w(px(sidebar_col_width))
                .h_full()
                .flex_none()
                .bg(theme.sidebar_bg)
                .border_l_1()
                .border_color(theme.border_preview)
                .overflow_hidden()
                .flex()
                .items_start()
                .justify_center()
                .child(scaled_sb);

            if overview_mode {
                let drag = DragPanelSubtree {
                    panel_id: active_pid,
                    title: active_title,
                    child_count,
                    position: Point::default(),
                };
                wrapper = wrapper
                    .cursor_grab()
                    .drag_over::<DragPanelSubtree>(move |s, _, _, _| s.bg(drop_hover))
                    .on_drop(cx.listener(move |this, drag: &DragPanelSubtree, window, cx| {
                        window.focus(&this.focus_handle);
                        this.state.relocate_panel(
                            drag.panel_id,
                            DropDestination::LocusSidebar(locus_id),
                        );
                        this.snap_camera_to_active_locus();
                        this.notify_state_changed(cx);
                    }))
                    .on_drag(drag, |info, pos, _, cx| cx.new(|_| info.clone().at(pos)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus_handle);
                        let now_ms = this.now_ms(cx);
                        this.state.note_user_interaction(now_ms);
                        this.editing_panel = None;
                        this.state.focus_panel(active_pid);
                        this.trigger_overview_toggle(false);
                        this.snap_camera_to_active_locus();
                        this.notify_state_changed(cx);
                    }));
            }
            wrapper.into_any_element()
        } else {
            // Pure right-to-left sliding drawer: outer clip grows `0 -> native_sidebar_w`
            // while inner `sidebar_1x1` stays fixed at `native_sidebar_w` anchored at `left_0()`
            // (zero internal reflow during slide!).
            div()
                .id(SharedString::from(format!("rsb-{}", locus_id.0)))
                .relative()
                .w(px(sidebar_col_width))
                .h_full()
                .flex_none()
                .overflow_hidden()
                .child(
                    sidebar_1x1
                        .absolute()
                        .left_0()
                        .top_0()
                        .border_l_1()
                        .border_color(theme.border_preview)
                        .on_scroll_wheel(cx.listener(Self::on_sidebar_scroll_wheel))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                let now_ms = this.now_ms(cx);
                                this.state.note_user_interaction(now_ms);
                                if !this.state.is_focus_in_sidebar() {
                                    this.editing_panel = None;
                                    this.state.focus_sidebar();
                                    this.notify_state_changed(cx);
                                }
                            }),
                        ),
                )
                .into_any_element()
        }
    }
}

fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    Hsla {
        h: a.h + (b.h - a.h) * t,
        s: a.s + (b.s - a.s) * t,
        l: a.l + (b.l - a.l) * t,
        a: a.a + (b.a - a.a) * t,
    }
}
