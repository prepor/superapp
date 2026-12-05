//! Unified continuous spatial workspace renderer (1:1 Stage <-> Smooth Live Zoom Overview).

use gpui::{AnyElement, Context, FontWeight, Point, SharedString, div, prelude::*, px, size};
use superapp_core::{Brick, DropDestination, OverlayMode, PanelPlacement, StageLayout};

use crate::overview::{DragPanelSubtree, compute_overview_grid};
use crate::render_ui::render_document;
use crate::scaled::ScaledSubtree;
use crate::theme::{FONT_KEYCAP, FONT_MONO, Theme};

use super::SuperappShell;

impl SuperappShell {
    pub(super) fn render_workspace(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let vw = self.last_viewport_width;
        let stage_h = (self.last_viewport_height - self.effective_footer_height()).max(200.0);
        let t = self.overview_spring.value.clamp(0.0, 1.0);
        let is_zoomed = t > 0.001;

        if !is_zoomed
            && let Some(fs_pid) = self.state.active_fullscreen_panel()
            && let Some(fs_el) = self.render_fullscreen_workspace(fs_pid, vw, theme, cx)
        {
            return fs_el;
        }

        let overview_interactive = t > 0.25;
        let locus_count = self.state.loci.len().max(1);

        // True aspect-preserving multi-column Overview grid (ZERO reflow, ZERO stepped font scaling):
        // Every Locus keeps the EXACT original screen aspect ratio (`vw : stage_h`) at every frame
        // (`locus_w = vw * scale`, `locus_h = stage_h * scale`), allowing multiple Loci per row!
        let grid = compute_overview_grid(locus_count, vw, stage_h);
        let scale = 1.0 + (grid.target_scale - 1.0) * t;
        let locus_w = vw * scale;
        let locus_h = stage_h * scale;
        let gap_now = grid.gap * t;
        let stride_x = locus_w + gap_now;
        let stride_y = locus_h + gap_now;

        let max_ov_scroll = (grid.content_height - stage_h).max(0.0);
        let scroll_offset_y = self.overview_scroll_y.clamp(0.0, max_ov_scroll) * t;

        let active_col = self.state.active_locus % grid.cols;
        let active_row = self.state.active_locus / grid.cols;
        let active_target_x =
            grid.origin_x + (active_col as f32) * (grid.tile_w_full + grid.gap);
        let active_target_y =
            grid.origin_y + (active_row as f32) * (grid.tile_h_full + grid.gap);
        // Zero-jump 2D interpolation:
        // - at t = 0: active locus fills (0, 0, vw, stage_h)
        // - at t = 1: slot i sits at (origin_x + col*(tile_w+gap), origin_y + row*(tile_h+gap) - scroll),
        //   independent of active_locus -> clicking ANY Locus zooms in with 0.0px jump!
        let active_x = active_target_x * t;
        let active_y = active_target_y * t - scroll_offset_y;

        // Paint inactive Loci first and active Locus last so the active Locus stays cleanly on top
        // throughout zoom-in / zoom-out transitions.
        let mut indices: Vec<usize> = if is_zoomed {
            (0..self.state.loci.len())
                .filter(|&i| i != self.state.active_locus)
                .collect()
        } else {
            Vec::new()
        };
        if self.state.active_locus < self.state.loci.len() {
            indices.push(self.state.active_locus);
        }

        let mut canvas = div()
            .id("unified-workspace")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(theme.canvas)
            .overflow_hidden()
            .when(overview_interactive, |d| {
                d.on_scroll_wheel(cx.listener(Self::on_overview_scroll_wheel))
            });

        // Aspect-matched `+ new locus` drop tile as the final slot of the Overview grid
        // (rendered before the active Locus so zooming into the active Locus sweeps over it).
        if is_zoomed {
            let new_idx = self.state.loci.len();
            let col = new_idx % grid.cols;
            let row = new_idx / grid.cols;
            let drop_x = active_x + (col as f32 - active_col as f32) * stride_x;
            let drop_y = active_y + (row as f32 - active_row as f32) * stride_y;
            if drop_x + locus_w > -2.0
                && drop_x < vw + 2.0
                && drop_y + locus_h > -2.0
                && drop_y < stage_h + 2.0
            {
                let drop_hover_bg = theme.drop_zone_hover_bg;
                let border_focus = theme.border_focused;
                canvas = canvas.child(
                    div()
                        .id("ov-new-locus-drop")
                        .absolute()
                        .left(px(drop_x))
                        .top(px(drop_y))
                        .w(px(locus_w))
                        .h(px(locus_h))
                        .rounded(px(12.0 * t))
                        .border_1()
                        .border_dashed()
                        .border_color(theme.border_preview)
                        .bg(theme.inset_bg)
                        .opacity(t)
                        .drag_over::<DragPanelSubtree>(move |s, _, _, _| {
                            s.bg(drop_hover_bg).border_color(border_focus)
                        })
                        .on_drop(cx.listener(|this, drag: &DragPanelSubtree, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state
                                .relocate_panel(drag.panel_id, DropDestination::NewLocus);
                            this.snap_camera_to_active_locus();
                            this.notify_state_changed(cx);
                        }))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(theme.ink_muted)
                                .child("+"),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(theme.ink_secondary)
                                .child("drop panel for new locus"),
                        ),
                );
            }
        }

        for l_idx in indices {
            let col = l_idx % grid.cols;
            let row = l_idx / grid.cols;
            let locus_x = active_x + (col as f32 - active_col as f32) * stride_x;
            let locus_y = active_y + (row as f32 - active_row as f32) * stride_y;
            // Viewport cull completely offscreen Loci during zoom animation!
            if locus_x + locus_w < -2.0
                || locus_x > vw + 2.0
                || locus_y + locus_h < -2.0
                || locus_y > stage_h + 2.0
            {
                continue;
            }
            canvas = canvas.child(self.render_locus_live(
                l_idx,
                locus_x,
                locus_y,
                locus_w,
                locus_h,
                stage_h,
                scale,
                t,
                is_zoomed,
                overview_interactive,
                theme,
                cx,
            ));
        }

        canvas.into_any_element()
    }

    /// Renders a single maximized panel occupying 100% of the stage with an unmistakable
    /// dark-ink `2px` frame and crisp `6px` outer inset (zero sibling/preview panels or sidebar).
    fn render_fullscreen_workspace(
        &self,
        panel_id: superapp_core::PanelId,
        vw: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let view = self.cached_panel_view(panel_id)?;
        let card_w = (vw - 12.0).max(200.0);
        let is_terminal = view
            .document
            .bricks
            .iter()
            .any(|b| matches!(b, Brick::Terminal(_)));
        let has_list_view = view
            .document
            .bricks
            .iter()
            .any(|b| matches!(b, Brick::ListView(_)));
        let body_scrolls =
            !is_terminal && (!has_list_view || crate::list_widget::panel_has_composite_list(&view));
        let panel_scroll = self.panel_scroll_handle(panel_id);
        if !has_list_view && !is_terminal {
            self.sync_agent_autoscroll(panel_id, &view, &panel_scroll, card_w);
        }
        let list_scrolls = has_list_view.then(|| self.list_scroll_handles_for_view(panel_id, &view));
        let terminal_ctx = self.terminal_render_ctx_for(panel_id, &view, false, 6.0, true, cx);
        let media_snapshots = self.media.snapshots_for_panel(panel_id);
        let entity = cx.entity().clone();
        let doc_elements = render_document(
            panel_id,
            &view,
            card_w,
            true,
            false,
            view.is_editable,
            self.editing_panel,
            self.active_form_field.as_ref(),
            true,
            self.pointer_hover_enabled,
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
        );

        let starts_with_header = matches!(
            view.document.bricks.first(),
            Some(superapp_core::Brick::Header { .. })
        );
        let ends_with_composer = matches!(
            view.document.bricks.last(),
            Some(superapp_core::Brick::Composer(_))
        );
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

        let body: AnyElement = if pinned_header.is_some() || pinned_composer.is_some() {
            let content_area = if body_scrolls {
                let mut sc = div()
                    .id(SharedString::from(format!("fs-pb-{}", panel_id.0)))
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
                            .px(px(24.0))
                            .pt(px(2.0))
                            .pb(px(22.0))
                            .flex()
                            .flex_col()
                            .gap(px(14.0))
                            .children(rest_elements),
                    );
                sc.style().restrict_scroll_to_axis = Some(true);
                sc.into_any_element()
            } else {
                div()
                    .id(SharedString::from(format!("fs-pb-{}", panel_id.0)))
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .px(px(24.0))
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
                            .px(px(24.0))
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
                            .px(px(24.0))
                            .pb(px(16.0))
                            .child(comp),
                    )
                })
                .into_any_element()
        } else {
            div()
                .id(SharedString::from(format!("fs-pb-{}", panel_id.0)))
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .when(body_scrolls, |d| {
                    let mut d = d.overflow_y_scroll().track_scroll(&panel_scroll);
                    d.style().restrict_scroll_to_axis = Some(true);
                    d
                })
                .when(!body_scrolls, |d| d.overflow_hidden())
                .when(!is_terminal, |d| d.px(px(24.0)).py(px(18.0)).gap(px(14.0)))
                .flex()
                .flex_col()
                .children(rest_elements)
                .into_any_element()
        };

        let accepts_external_drop = matches!(
            self.state.panels.get(&panel_id).map(|p| &p.state),
            Some(superapp_core::PanelState::MailDraft {
                sent: false,
                restore_state: superapp_core::DraftRestoreState::Ready,
                ..
            }) | Some(superapp_core::PanelState::FilesDir {
                pick_asker_id: None,
                ..
            })
        );
        let drop_hl = theme.drop_highlight_bg;
        Some(
            div()
                .id("unified-workspace")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .bg(theme.canvas)
                .p(px(6.0))
                .overflow_hidden()
                .child(
                    div()
                        .id(SharedString::from(format!("fs-panel-{}", panel_id.0)))
                        .size_full()
                        .rounded(px(8.0))
                        .bg(theme.panel_focused_bg)
                        .border_2()
                        .border_color(theme.ink)
                        .shadow(theme.panel_shadow(true))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .when(accepts_external_drop, |d| {
                            d.drag_over::<gpui::ExternalPaths>(move |s, _, _, _| s.bg(drop_hl))
                                .on_drop(cx.listener(
                                    move |this, paths: &gpui::ExternalPaths, window, cx| {
                                        window.focus(&this.focus_handle);
                                        this.handle_os_external_drop(panel_id, paths.paths(), cx);
                                    },
                                ))
                        })
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                let now_ms = this.now_ms(cx);
                                this.state.note_user_interaction(now_ms);
                            }),
                        )
                        .child(body),
                )
                .into_any_element(),
        )
    }

    /// Renders a single Locus using THE EXACT SAME 1:1 live panels, GPU-scaled smoothly
    /// by isotropic `scale` (`1.0 -> target_scale`) via `ScaledSubtree` while keeping the
    /// exact original screen aspect ratio.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_locus_live(
        &self,
        locus_idx: usize,
        locus_x: f32,
        locus_y: f32,
        locus_w: f32,
        locus_h: f32,
        stage_h: f32,
        scale: f32,
        t: f32,
        is_zoomed: bool,
        overview_mode: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locus = &self.state.loci[locus_idx];
        let locus_id = locus.id;
        let is_active_locus = locus_idx == self.state.active_locus;

        let native_sidebar_w = (self.last_viewport_width / 3.0).round();
        let s = if is_active_locus {
            self.sidebar_spring.value.clamp(0.0, 1.0)
        } else if locus.sidebar_open {
            1.0
        } else {
            0.0
        };
        // Exact isotropic ratio of the original screen:
        // - sidebar open (`s = 1`): 2/3 Main + 1/3 live Sidebar scaled cleanly by `scale`
        // - sidebar closed (`s = 0`): 100% Main scaled cleanly by `scale` (zero clipping!)
        let sidebar_w_scaled = (native_sidebar_w * s * scale).min(locus_w);
        let stage_w_scaled = (locus_w - sidebar_w_scaled).max(0.0);

        // Smoothly move and adapt everything in Main in 1:1 lockstep with the right-to-left
        // sidebar slide (`s: 0.0 -> 1.0`), while keeping Overview zoom 100% reflow-free!
        let layout = if s <= 0.001 {
            self.state.compute_layout_for_locus(
                locus_idx,
                self.last_viewport_width,
                Some(false),
                false,
            )
        } else if s >= 0.999 {
            self.state.compute_layout_for_locus(
                locus_idx,
                self.last_viewport_width,
                Some(true),
                false,
            )
        } else {
            let closed = self.state.compute_layout_for_locus(
                locus_idx,
                self.last_viewport_width,
                Some(false),
                false,
            );
            let open = self.state.compute_layout_for_locus(
                locus_idx,
                self.last_viewport_width,
                Some(true),
                false,
            );
            interpolate_stage_layout(&closed, &open, s)
        };

        let render_camera_x = if is_active_locus {
            self.camera_spring.value.clamp(0.0, layout.max_scroll)
        } else {
            locus.camera_x.clamp(0.0, layout.max_scroll)
        };

        let hierarchy = &locus.main;
        let focus_in_main = is_active_locus && !self.state.is_focus_in_sidebar();
        let panel_interactive = !is_zoomed && is_active_locus;
        let card_1x1_h = (stage_h - 24.0).max(120.0);
        let entity = cx.entity().clone();

        let main_panels: Vec<AnyElement> = layout
            .placements
            .iter()
            .filter_map(|placement| {
                let left_px = (placement.x - render_camera_x) * scale;
                let width_px = placement.width * scale;
                // Viewport cull horizontally offscreen panels!
                if left_px + width_px < -2.0 || left_px > stage_w_scaled + 2.0 {
                    return None;
                }
                let panel_id = hierarchy.panels.get(placement.index).copied()?;
                let view = self.cached_panel_view(panel_id)?;
                let is_focused = focus_in_main && placement.is_focused;
                let is_preview = placement.is_preview;
                let has_preview_child = hierarchy.preview_index() == Some(placement.index + 1);
                let child_count = hierarchy.panels.len().saturating_sub(placement.index + 1);

                let is_terminal = view
                    .document
                    .bricks
                    .iter()
                    .any(|b| matches!(b, Brick::Terminal(_)));
                let has_list_view = view
                    .document
                    .bricks
                    .iter()
                    .any(|b| matches!(b, Brick::ListView(_)));
                let body_scrolls = !is_terminal
                    && (!has_list_view || crate::list_widget::panel_has_composite_list(&view));
                let panel_scroll = self.panel_scroll_handle(panel_id);
                if panel_interactive && !has_list_view && !is_terminal {
                    self.sync_agent_autoscroll(panel_id, &view, &panel_scroll, placement.width);
                }
                let list_scrolls = (panel_interactive && has_list_view)
                    .then(|| self.list_scroll_handles_for_view(panel_id, &view));
                let terminal_ctx = self.terminal_render_ctx_for(
                    panel_id,
                    &view,
                    is_zoomed,
                    11.0,
                    is_focused || is_preview,
                    cx,
                );
                let media_snapshots = self.media.snapshots_for_panel(panel_id);

                let entity_for_blocks = entity.clone();
                let doc_elements = render_document(
                    panel_id,
                    &view,
                    placement.width,
                    is_focused,
                    has_preview_child,
                    view.is_editable,
                    self.editing_panel,
                    self.active_form_field.as_ref(),
                    panel_interactive,
                    panel_interactive && self.pointer_hover_enabled,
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
                        entity_for_blocks.update(cx, |shell, cx| {
                            shell.handle_block_event(ev, window, cx);
                        });
                    },
                );

                // Exact native 1:1 live panel body (NEVER reflows during zoom!)
                // Pin `Brick::Header` identically at the top of EVERY panel so titles across adjacent
                // panels (ListView + Email Thread + Draft + Detail) stay 100% horizontally aligned
                // even while scrolling, and the full email title remains visible & selectable!
                let starts_with_header = matches!(
                    view.document.bricks.first(),
                    Some(superapp_core::Brick::Header { .. })
                );
                let ends_with_composer = matches!(
                    view.document.bricks.last(),
                    Some(superapp_core::Brick::Composer(_))
                );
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

                let body: AnyElement = if pinned_header.is_some() || pinned_composer.is_some() {
                    let content_area = if panel_interactive && body_scrolls {
                        let mut sc = div()
                            .id(SharedString::from(format!("pb-{}-{}", locus_id.0, panel_id.0)))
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
                                    .pb(px(20.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(14.0))
                                    .children(rest_elements),
                            );
                        sc.style().restrict_scroll_to_axis = Some(true);
                        sc.into_any_element()
                    } else {
                        div()
                            .id(SharedString::from(format!("pb-{}-{}", locus_id.0, panel_id.0)))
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
                                    .pb(px(16.0))
                                    .child(comp),
                            )
                        })
                        .into_any_element()
                } else {
                    div()
                        .id(SharedString::from(format!("pb-{}-{}", locus_id.0, panel_id.0)))
                        .flex_1()
                        .w_full()
                        .min_w_0()
                        .min_h_0()
                        .when(panel_interactive && body_scrolls, |d| {
                            let mut d = d.overflow_y_scroll().track_scroll(&panel_scroll);
                            d.style().restrict_scroll_to_axis = Some(true);
                            d
                        })
                        .when(!panel_interactive || !body_scrolls, |d| d.overflow_hidden())
                        .when(!is_terminal, |d| d.px(px(20.0)).py(px(18.0)).gap(px(14.0)))
                        .flex()
                        .flex_col()
                        .children(rest_elements)
                        .into_any_element()
                };

                let card_1x1 = div()
                    .w(px(placement.width))
                    .when(is_zoomed, |d| d.h(px(card_1x1_h)))
                    .rounded(px(12.0))
                    .bg(if is_focused || is_preview {
                        theme.panel_focused_bg
                    } else {
                        theme.panel_bg
                    })
                    .border_1()
                    .border_color(if is_focused {
                        theme.border_focused
                    } else if is_preview {
                        theme.border_preview
                    } else {
                        theme.border
                    })
                    .when(is_focused || !is_zoomed, |d| {
                        d.shadow(theme.panel_shadow(is_focused))
                    })
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(body);

                if is_zoomed {
                    // Continuous isotropic GPU-scaled wrapper (ZERO reflow, ZERO stepped font pops!)
                    let height_px = card_1x1_h * scale;
                    let radius = (12.0 * scale).max(4.0);
                    let border_focus = theme.border_focused;
                    let mut hit = div()
                        .id(SharedString::from(format!("sp-{}-{}", locus_id.0, panel_id.0)))
                        .absolute()
                        .top(px(12.0 * scale))
                        .left(px(left_px))
                        .w(px(width_px))
                        .h(px(height_px))
                        .child(ScaledSubtree::new(
                            card_1x1,
                            size(px(placement.width), px(card_1x1_h)),
                            scale,
                            scale,
                        ));

                    if overview_mode {
                        let drag = DragPanelSubtree {
                            panel_id,
                            title: view.title.clone(),
                            child_count,
                            position: Point::default(),
                        };
                        hit = hit
                            .cursor_grab()
                            .rounded(px(radius))
                            .child(
                                // Non-shifting hover outline painted above the scaled card
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(px(radius))
                                    .border_1()
                                    .border_color(gpui::transparent_black())
                                    .hover(move |s| s.border_color(border_focus)),
                            )
                            .on_drag(drag, |info, pos, _, cx| cx.new(|_| info.clone().at(pos)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                window.focus(&this.focus_handle);
                                let now_ms = this.now_ms(cx);
                                this.state.note_user_interaction(now_ms);
                                this.editing_panel = None;
                                this.state.focus_panel(panel_id);
                                this.trigger_overview_toggle(false);
                                this.snap_camera_to_active_locus();
                                this.notify_state_changed(cx);
                            }));
                    }
                    Some(hit.into_any_element())
                } else {
                    let accepts_external_drop = panel_interactive
                        && matches!(
                            self.state.panels.get(&panel_id).map(|p| &p.state),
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
                    Some(
                        card_1x1
                            .id(SharedString::from(format!("sp-{}-{}", locus_id.0, panel_id.0)))
                            .absolute()
                            .top(px(12.0))
                            .bottom(px(12.0))
                            .left(px(left_px))
                            .when(accepts_external_drop, |d| {
                                d.drag_over::<gpui::ExternalPaths>(move |s, _, _, _| {
                                    s.bg(ext_drop_hl)
                                })
                                .on_drop(cx.listener(
                                    move |this, paths: &gpui::ExternalPaths, window, cx| {
                                        window.focus(&this.focus_handle);
                                        this.handle_os_external_drop(panel_id, paths.paths(), cx);
                                    },
                                ))
                            })
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    window.focus(&this.focus_handle);
                                    let now_ms = this.now_ms(cx);
                                    this.state.note_user_interaction(now_ms);
                                    if this.state.focused_panel_id() != Some(panel_id) {
                                        this.editing_panel = None;
                                        this.state.focus_panel(panel_id);
                                        // Clear any stale pressed_link from another/unmounted block
                                        // so non-link clicks on this panel pan immediately, while a
                                        // live link press inside this panel defers camera motion.
                                        let pressing_link_here = {
                                            let sel = this.selection.borrow();
                                            let prefix = format!("p{}-", panel_id.0);
                                            sel.dragging
                                                && sel.pressed_link.is_some()
                                                && sel
                                                    .active_block
                                                    .as_deref()
                                                    .is_some_and(|b| b.starts_with(&prefix))
                                        };
                                        if !pressing_link_here {
                                            let mut sel = this.selection.borrow_mut();
                                            if sel.pressed_link.is_some() {
                                                sel.dragging = false;
                                                sel.pressed_link = None;
                                            }
                                        }
                                        this.animate_camera_to_focus();
                                        this.notify_state_changed(cx);
                                    }
                                }),
                            )
                            .into_any_element(),
                    )
                }
            })
            .collect();

        // Main stage horizontal scrollbar indicator (only at 1:1 when scrollable)
        let show_scroll_bar = !is_zoomed && is_active_locus && layout.max_scroll > 2.0;
        let thumb_ratio = (layout.stage_width / layout.content_width.max(1.0)).clamp(0.12, 1.0);
        let progress = if layout.max_scroll > 0.0 {
            (render_camera_x / layout.max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let track_w = (stage_w_scaled - 32.0).max(80.0);
        let thumb_w = (track_w * thumb_ratio).max(36.0);
        let thumb_x = (track_w - thumb_w) * progress;

        let drop_hl = theme.drop_highlight_bg;
        let mut main_stage = div()
            .id(SharedString::from(format!("ms-{}", locus_id.0)))
            .relative()
            .w(px(stage_w_scaled))
            .h_full()
            .overflow_hidden()
            .when(panel_interactive, |d| {
                d.on_scroll_wheel(cx.listener(Self::on_stage_scroll_wheel))
            })
            .when(overview_mode, |d| {
                d.cursor_pointer()
                    .drag_over::<DragPanelSubtree>(move |s, _, _, _| s.bg(drop_hl))
                    .on_drop(cx.listener(move |this, drag: &DragPanelSubtree, window, cx| {
                        window.focus(&this.focus_handle);
                        this.state
                            .relocate_panel(drag.panel_id, DropDestination::LocusMain(locus_id));
                        this.snap_camera_to_active_locus();
                        this.notify_state_changed(cx);
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus_handle);
                        this.editing_panel = None;
                        this.state.switch_locus_index(locus_idx);
                        this.trigger_overview_toggle(false);
                        this.snap_camera_to_active_locus();
                        this.notify_state_changed(cx);
                    }))
            })
            .children(main_panels)
            .when(show_scroll_bar, |this| {
                this.child(
                    div()
                        .absolute()
                        .bottom(px(3.0))
                        .left(px(16.0))
                        .w(px(track_w))
                        .h(px(3.0))
                        .rounded_full()
                        .bg(theme.border)
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left(px(thumb_x))
                                .w(px(thumb_w))
                                .h(px(3.0))
                                .rounded_full()
                                .bg(theme.ink_secondary),
                        ),
                )
            });

        // Empty Main Stage placeholder (when main hierarchy was moved to sidebar)
        if hierarchy.is_empty() {
            if is_zoomed {
                main_stage = main_stage.child(
                    div()
                        .absolute()
                        .inset(px(12.0 * scale))
                        .rounded(px((10.0 * scale).max(4.0)))
                        .border_1()
                        .border_dashed()
                        .border_color(theme.border_preview)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child("drop panel here"),
                );
            } else if is_active_locus {
                let active_sb_root = locus
                    .active_sidebar_hierarchy()
                    .and_then(|h| h.panels.first().copied());
                main_stage = main_stage.child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(theme.ink_muted)
                                .child("main stage empty"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "ms-empty-launch-{}",
                                            locus_id.0
                                        )))
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .bg(theme.panel_focused_bg)
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_size(px(11.5))
                                        .text_color(theme.ink)
                                        .cursor_pointer()
                                        .hover(|s| s.border_color(theme.border_focused))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            window.focus(&this.focus_handle);
                                            this.state.launcher_selected = 0;
                                            this.launcher_scroll
                                                .set_offset(gpui::point(px(0.0), px(0.0)));
                                            this.state.overlay = OverlayMode::Launcher;
                                            this.launcher_cursor
                                                .borrow_mut()
                                                .move_to_end(&this.state.launcher_query);
                                            this.notify_ui_only_changed(cx);
                                        }))
                                        .child("Launch ⌘K"),
                                )
                                .when_some(active_sb_root, |row, sb_root| {
                                    row.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "ms-empty-promote-{}",
                                                locus_id.0
                                            )))
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(6.0))
                                            .bg(theme.inset_bg)
                                            .border_1()
                                            .border_color(theme.border)
                                            .text_size(px(11.5))
                                            .text_color(theme.ink_secondary)
                                            .cursor_pointer()
                                            .hover(|s| {
                                                s.bg(theme.cursor_bg)
                                                    .border_color(theme.border_focused)
                                                    .text_color(theme.ink)
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                window.focus(&this.focus_handle);
                                                this.state.move_panel_to_current_main(sb_root);
                                                this.snap_camera_to_active_locus();
                                                this.notify_state_changed(cx);
                                            }))
                                            .child("Move Sidebar Here ⇧⌘M"),
                                    )
                                }),
                        ),
                );
            }
        }

        // Quiet right-edge indicator when the Sidebar is closed (pushed left & fades out smoothly as sidebar slides in)
        if !is_zoomed && is_active_locus && !locus.sidebar.is_empty() && s < 0.35 {
            let cue_opacity = ((0.35 - s) / 0.35).clamp(0.0, 1.0);
            let sb_count = locus.sidebar.len();
            let dot_count = sb_count.min(4);
            let tab_h = 56.0 + (dot_count as f32) * 7.0;
            let tab_top = ((stage_h - tab_h) * 0.5).max(24.0);
            main_stage = main_stage.child(
                div()
                    .id(SharedString::from(format!("sb-edge-cue-{}", locus_id.0)))
                    .absolute()
                    .right_0()
                    .top(px(tab_top))
                    .w(px(20.0))
                    .h(px(tab_h))
                    .rounded_l(px(8.0))
                    .bg(theme.sidebar_bg)
                    .border_t_1()
                    .border_b_1()
                    .border_l_1()
                    .border_color(theme.border_preview)
                    .opacity(cue_opacity)
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(theme.panel_focused_bg)
                            .border_color(theme.border_focused)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus_handle);
                        this.state.toggle_sidebar();
                        this.animate_camera_to_focus();
                        this.notify_state_changed(cx);
                    }))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.ink_secondary)
                            .child("‹"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(3.0))
                            .children((0..dot_count).map(|di| {
                                let is_act = di == locus.active_sidebar;
                                div()
                                    .w(px(if is_act { 4.5 } else { 3.5 }))
                                    .h(px(if is_act { 4.5 } else { 3.5 }))
                                    .rounded_full()
                                    .bg(if is_act {
                                        theme.ink
                                    } else {
                                        theme.border_preview
                                    })
                            })),
                    )
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(9.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.ink_secondary)
                            .child(format!("{}", sb_count)),
                    ),
            );
        }

        // Right-edge drop strip in Overview when a Locus's sidebar is closed (so DnD to sidebar
        // always works while preserving the Locus's exact full-width screen ratio!)
        if overview_mode && s < 0.5 {
            let sb_count = locus.sidebar.len();
            let dot_count = sb_count.min(4);
            let drop_hover = theme.drop_zone_hover_bg;
            let border_focus = theme.border_focused;
            main_stage = main_stage.child(
                div()
                    .id(SharedString::from(format!("ov-sb-drop-{}", locus_id.0)))
                    .absolute()
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .w(px(42.0))
                    .bg(theme.drop_zone_bg)
                    .border_l_1()
                    .border_color(theme.border_preview)
                    .drag_over::<DragPanelSubtree>(move |s, _, _, _| {
                        s.bg(drop_hover).border_color(border_focus)
                    })
                    .on_drop(cx.listener(move |this, drag: &DragPanelSubtree, window, cx| {
                        window.focus(&this.focus_handle);
                        this.state.relocate_panel(
                            drag.panel_id,
                            DropDestination::LocusSidebar(locus_id),
                        );
                        this.snap_camera_to_active_locus();
                        this.notify_state_changed(cx);
                    }))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .when(dot_count > 0, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(3.0))
                                .children((0..dot_count).map(|di| {
                                    let is_act = di == locus.active_sidebar;
                                    div()
                                        .w(px(4.0))
                                        .h(px(if is_act { 10.0 } else { 4.0 }))
                                        .rounded_full()
                                        .bg(if is_act {
                                            theme.ink
                                        } else {
                                            theme.border_preview
                                        })
                                })),
                        )
                    })
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(8.5))
                            .text_color(theme.ink_muted)
                            .child(if sb_count > 0 {
                                format!("{}sb", sb_count)
                            } else {
                                "sb".into()
                            }),
                    ),
            );
        }

        let sidebar_el = if sidebar_w_scaled > 0.5 {
            Some(self.render_sidebar_live(
                locus_idx,
                sidebar_w_scaled,
                native_sidebar_w,
                stage_h,
                scale,
                s > 0.005,
                is_zoomed,
                overview_mode,
                theme,
                cx,
            ))
        } else {
            None
        };

        // Crisp text overlay showing the title of the Locus's main panel in Overview
        let title_overlay = if t > 0.15 {
            let main_title = self.state.locus_main_title(locus_idx);
            let panel_count = locus.main.panels.len();
            let sb_count = locus.sidebar.len();
            let badge_opacity = ((t - 0.15) / 0.35).clamp(0.0, 1.0);
            let meta = if sb_count > 0 {
                format!("{}p · {}sb", panel_count, sb_count)
            } else {
                format!("{}p", panel_count)
            };
            let keycap = if locus_idx < 9 {
                format!("⌘{}", locus_idx + 1)
            } else {
                format!("#{}", locus_idx + 1)
            };
            Some(
                div()
                    .id(SharedString::from(format!("ov-title-{}", locus_id.0)))
                    .absolute()
                    .left(px(10.0))
                    .bottom(px(10.0))
                    .max_w(px((locus_w - 64.0).max(96.0)))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .bg(theme.frosted_surface_bg)
                    .border_1()
                    .border_color(if is_active_locus {
                        theme.border_focused
                    } else {
                        theme.border
                    })
                    .shadow(theme.panel_shadow(true))
                    .opacity(badge_opacity)
                    .when(overview_mode, |d| {
                        d.cursor_pointer().on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                window.focus(&this.focus_handle);
                                this.editing_panel = None;
                                this.state.switch_locus_index(locus_idx);
                                this.trigger_overview_toggle(false);
                                this.snap_camera_to_active_locus();
                                this.notify_state_changed(cx);
                            },
                        ))
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        div()
                            .flex_none()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(if is_active_locus {
                                theme.ink
                            } else {
                                theme.keycap_bg
                            })
                            .font_family(FONT_KEYCAP)
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_active_locus {
                                theme.ink_inverse
                            } else {
                                theme.ink_secondary
                            })
                            .child(keycap),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.ink)
                            .child(main_title),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(FONT_MONO)
                            .text_size(px(9.5))
                            .text_color(theme.ink_muted)
                            .child(meta),
                    ),
            )
        } else {
            None
        };

        div()
            .id(SharedString::from(format!("locus-frame-{}", locus_id.0)))
            .absolute()
            .when(is_zoomed, |d| {
                d.left(px(locus_x))
                    .top(px(locus_y))
                    .w(px(locus_w))
                    .h(px(locus_h))
            })
            .when(!is_zoomed, |d| d.inset_0())
            .rounded(px(12.0 * t))
            .bg(theme.canvas)
            .when(t > 0.05, |d| {
                d.border_1().border_color(if is_active_locus {
                    theme.border_focused.opacity(t)
                } else {
                    theme.border.opacity(t)
                })
            })
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(main_stage)
            .when_some(sidebar_el, |d, sb| {
                d.child(
                    div()
                        .w(px(sidebar_w_scaled))
                        .h_full()
                        .flex_none()
                        .shadow(theme.sidebar_shadow(s, scale))
                        .child(sb),
                )
            })
            .when_some(title_overlay, |d, ov| d.child(ov))
            .into_any_element()
    }
}

pub(super) fn interpolate_stage_layout(
    closed: &StageLayout,
    open: &StageLayout,
    s: f32,
) -> StageLayout {
    let lerp = |a: f32, b: f32| a + (b - a) * s;
    let placements = closed
        .placements
        .iter()
        .zip(open.placements.iter())
        .map(|(c, o)| PanelPlacement {
            index: o.index,
            x: lerp(c.x, o.x),
            width: lerp(c.width, o.width),
            requested_units: o.requested_units,
            is_focused: o.is_focused,
            is_preview: o.is_preview,
        })
        .collect();

    StageLayout {
        viewport_width: closed.viewport_width,
        sidebar_width: lerp(closed.sidebar_width, open.sidebar_width),
        stage_width: lerp(closed.stage_width, open.stage_width),
        content_width: lerp(closed.content_width, open.content_width),
        camera_x: lerp(closed.camera_x, open.camera_x),
        max_scroll: lerp(closed.max_scroll, open.max_scroll),
        placements,
    }
}
