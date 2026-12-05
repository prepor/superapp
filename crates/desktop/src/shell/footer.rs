//! Single-row Shared Footer bar (Focused Actions | Preview Actions | Global Alerts | `?` Help).

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Context, Element, ElementId, FontWeight, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, ScrollStrategy, SharedString, Window, div,
    prelude::*, px,
};
use superapp_core::{OverlayMode, PanelAction, Tone};

use crate::theme::{FONT_KEYCAP, FONT_MONO, Theme};

use super::{FOOTER_HEIGHT, SuperappShell};

impl SuperappShell {
    pub(super) fn effective_footer_height(&self) -> f32 {
        self.measured_footer_height.get().max(FOOTER_HEIGHT)
    }

    pub(super) fn render_footer(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let footer = self.cached_footer_snapshot();
        let focused_id = self.state.focused_panel_id();
        let preview_id = self.state.preview_panel_id();
        let is_fullscreen = self.state.is_fullscreen();
        let show_preview_group = footer.has_preview && !footer.preview_actions.is_empty();

        // Consolidate multiple error alerts into one calm pill showing the latest error + count,
        // while keeping active non-error alerts (e.g. Undo-Send countdown) independently visible.
        let mut visible_alerts: Vec<(&superapp_core::GlobalAlert, usize)> = Vec::new();
        let mut latest_err: Option<&superapp_core::GlobalAlert> = None;
        let mut err_count: usize = 0;
        for alert in &footer.global_alerts {
            if alert.tone == Tone::Alert {
                err_count += 1;
                latest_err = Some(alert);
            } else {
                visible_alerts.push((alert, 0));
            }
        }
        if let Some(err_alert) = latest_err {
            visible_alerts.push((err_alert, err_count.saturating_sub(1)));
        }

        let footer_el = div()
            .min_h(px(FOOTER_HEIGHT))
            .flex_none()
            .bg(theme.footer_bg)
            .when(is_fullscreen, |d| d.border_t_2().border_color(theme.ink))
            .when(!is_fullscreen, |d| d.border_t_1().border_color(theme.border))
            .px(px(16.0))
            .py(px(8.0))
            .flex()
            .flex_row()
            .items_start()
            .justify_between()
            .gap(px(14.0))
            // Left: Focused Actions + (optional) Preview Actions — wraps smoothly onto a 2nd line
            // only in rare cases where combined actions exceed the available width.
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(6.0))
                    .gap_y(px(6.0))
                    .min_w_0()
                    .flex_1()
                    .children(footer.focused_actions.iter().enumerate().map(|(i, act)| {
                        render_footer_chip(format!("fa-{}", i), act, false, theme, {
                            let aid = act.id.clone();
                            cx.listener(move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.refresh_calendar_clock();
                                if let Some(pid) = focused_id {
                                    if aid == "notes.toggle_mode" {
                                        this.toggle_note_mode_for_panel(pid);
                                    } else if aid == "terminal.find" {
                                        this.open_terminal_find_bar(pid);
                                    } else {
                                        this.state.run_panel_action(pid, &aid);
                                    }
                                    if aid == "draft.append_bullet"
                                        && this.editing_panel == Some(pid)
                                        && let Some(text) = this
                                            .state
                                            .panels
                                            .get(&pid)
                                            .and_then(|p| p.editor_text())
                                    {
                                        this.editor_cursor.borrow_mut().move_to_end(text);
                                    }
                                    this.scroll_focused_list_to_cursor(ScrollStrategy::Center);
                                    this.flush_effects(cx);
                                    this.animate_camera_to_focus();
                                    this.notify_state_changed(cx);
                                }
                            })
                        })
                    }))
                    .when(show_preview_group, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .h(px(20.0))
                                .ml(px(4.0))
                                .pl(px(10.0))
                                .pr(px(2.0))
                                .border_l_1()
                                .border_color(theme.border)
                                .flex()
                                .items_center()
                                .text_size(px(11.0))
                                .text_color(theme.ink_muted)
                                .child("›"),
                        )
                        .children(footer.preview_actions.iter().enumerate().map(
                            |(i, act)| {
                                render_footer_chip(format!("pa-{}", i), act, true, theme, {
                                    let aid = act.id.clone();
                                    cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus_handle);
                                        this.refresh_calendar_clock();
                                        if let Some(pid) = preview_id {
                                            this.state.run_panel_action(pid, &aid);
                                            this.flush_effects(cx);
                                            this.animate_camera_to_focus();
                                            this.notify_state_changed(cx);
                                        }
                                    })
                                })
                            },
                        ))
                    }),
            )
            // Right: Global Errors & Actionable Global Notifications ONLY + quiet `?` Help button
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .flex_none()
                    .children(visible_alerts.into_iter().map(|(alert, extra_count)| {
                        render_footer_alert_pill(alert, extra_count, theme, cx)
                    }))
                    .when(is_fullscreen, |row| {
                        row.child(
                            div()
                                .id("footer-fullscreen-btn")
                                .h(px(24.0))
                                .px(px(9.0))
                                .rounded(px(6.0))
                                .bg(theme.ink)
                                .border_1()
                                .border_color(theme.ink)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.88))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    window.focus(&this.focus_handle);
                                    if this.state.exit_fullscreen() {
                                        this.restore_camera_after_fullscreen_exit();
                                        this.notify_state_changed(cx);
                                    }
                                }))
                                .child(
                                    div()
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.ink_inverse)
                                        .child("FULLSCREEN"),
                                )
                                .child(
                                    div()
                                        .font_family(FONT_KEYCAP)
                                        .text_size(px(10.0))
                                        .text_color(theme.ink_inverse.opacity(0.75))
                                        .child("⇧⌘F · Esc"),
                                ),
                        )
                    })
                    .when(!is_fullscreen && !self.state.overview_open, |row| {
                        row.child(
                            div()
                                .id("footer-fullscreen-btn")
                                .w(px(24.0))
                                .h(px(24.0))
                                .rounded(px(6.0))
                                .bg(theme.inset_bg)
                                .border_1()
                                .border_color(theme.border)
                                .flex()
                                .items_center()
                                .justify_center()
                                .font_family(FONT_KEYCAP)
                                .text_size(px(12.0))
                                .text_color(theme.ink_secondary)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.cursor_bg).text_color(theme.ink))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    window.focus(&this.focus_handle);
                                    this.state.overlay = OverlayMode::None;
                                    if this.state.toggle_fullscreen() {
                                        this.notify_state_changed(cx);
                                    }
                                }))
                                .child("⤢"),
                        )
                    })
                    .child(
                        div()
                            .id("footer-help-btn")
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded(px(6.0))
                            .bg(theme.inset_bg)
                            .border_1()
                            .border_color(if self.state.overlay == OverlayMode::Help {
                                theme.border_focused
                            } else {
                                theme.border
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_family(FONT_MONO)
                            .text_size(px(11.0))
                            .text_color(theme.ink_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.cursor_bg).text_color(theme.ink))
                            .on_click(cx.listener(|this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.state.overview_open = false;
                                this.overview_spring.set_target(0.0);
                                let blurred = if this.state.overlay == OverlayMode::Help {
                                    this.state.overlay = OverlayMode::None;
                                    this.help_query.clear();
                                    false
                                } else {
                                    this.open_help_overlay()
                                };
                                if blurred {
                                    this.notify_state_changed(cx);
                                } else {
                                    this.notify_ui_only_changed(cx);
                                }
                            }))
                            .child("?"),
                    ),
            )
            .into_any_element();

        FooterHeightTracker {
            child: footer_el,
            measured: self.measured_footer_height.clone(),
        }
        .into_any_element()
    }
}

/// Zero-Taffy-node pass-through wrapper that captures the footer's exact rendered height
/// (42px single-line vs ~71px wrapped 2-line) so Overview / Sidebar / page-scroll stage math
/// stays pixel-exact when rare action-heavy views wrap onto a second row.
struct FooterHeightTracker {
    child: AnyElement,
    measured: Rc<Cell<f32>>,
}

impl IntoElement for FooterHeightTracker {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for FooterHeightTracker {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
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
        self.child.prepaint(window, cx);
        let h: f32 = bounds.size.height.into();
        if h.is_finite() && h >= FOOTER_HEIGHT && (h - self.measured.get()).abs() > 0.5 {
            self.measured.set(h);
            window.refresh();
        }
        #[cfg(feature = "test-harness")]
        if let Some(probe) = cx.try_global::<crate::test_probe::DesktopTestProbe>() {
            probe.record_footer_bounds(bounds);
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

fn render_footer_chip(
    id: String,
    act: &PanelAction,
    is_preview: bool,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    // Preview actions ONLY display an explicit `preview_shortcut`
    // (never implicitly fall back to the focused panel's shortcut).
    let key_hint = if is_preview {
        act.preview_shortcut.as_ref()
    } else {
        act.shortcut.as_ref()
    };

    let is_alert = act.tone == Tone::Alert;
    let is_strong = act.tone == Tone::Strong;

    let fg = if !act.enabled {
        theme.ink_muted.opacity(0.45)
    } else if is_alert {
        theme.alert
    } else if is_strong {
        theme.ink
    } else {
        theme.ink_secondary
    };

    div()
        .id(SharedString::from(id))
        .flex_none()
        .h(px(24.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .bg(if !act.enabled {
            gpui::transparent_black()
        } else if is_alert {
            theme.alert_soft
        } else {
            theme.inset_bg
        })
        .border_1()
        .border_color(if !act.enabled {
            theme.border_subtle
        } else if is_alert {
            theme.alert.opacity(0.35)
        } else {
            theme.border
        })
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .when(act.enabled, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(theme.cursor_bg))
                .on_click(on_click)
        })
        .when_some(key_hint.cloned(), |d, sc| {
            d.child(
                div()
                    .h(px(17.0))
                    .px(px(4.5))
                    .rounded(px(3.5))
                    .bg(theme.keycap_bg)
                    .border_1()
                    .border_color(theme.keycap_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(FONT_KEYCAP)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.ink_secondary)
                    .child(sc),
            )
        })
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(if is_strong {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(fg)
                .child(act.label.clone()),
        )
        .into_any_element()
}

fn render_footer_alert_pill(
    alert: &superapp_core::GlobalAlert,
    extra_count: usize,
    theme: &Theme,
    cx: &mut Context<SuperappShell>,
) -> AnyElement {
    let aid = alert.id;
    let is_err = alert.tone == Tone::Alert;
    let msg_single = alert.message.split_whitespace().collect::<Vec<_>>().join(" ");
    let action_text = if extra_count > 0 {
        format!("{} ({})", alert.action_label, extra_count + 1)
    } else {
        alert.action_label.clone()
    };

    let border_col = if is_err {
        theme.alert.opacity(0.28)
    } else {
        theme.border_preview
    };
    let divider_col = if is_err {
        theme.alert.opacity(0.20)
    } else {
        theme.border
    };
    let hover_bg = if is_err {
        theme.alert.opacity(0.09)
    } else {
        theme.cursor_bg
    };

    let pill = div()
        .id(SharedString::from(format!("ga-{}", aid)))
        .h(px(24.0))
        .flex_none()
        .overflow_hidden()
        .rounded(px(6.0))
        .bg(if is_err {
            theme.alert_soft
        } else {
            theme.panel_focused_bg
        })
        .border_1()
        .border_color(border_col)
        .flex()
        .flex_row()
        .items_center()
        .child(
            div()
                .id(SharedString::from(format!("ga-msg-{}", aid)))
                .h_full()
                .px(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.focus_handle);
                    this.overview_spring.set_target(0.0);
                    this.state.trigger_global_alert(aid);
                    this.flush_effects(cx);
                    this.animate_camera_to_focus();
                    this.notify_state_changed(cx);
                }))
                .child(
                    div()
                        .w(px(5.5))
                        .h(px(5.5))
                        .flex_none()
                        .rounded_full()
                        .bg(if is_err { theme.alert } else { theme.signal }),
                )
                .child(
                    div()
                        .min_w_0()
                        .max_w(px(220.0))
                        .h(px(16.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .line_clamp(1)
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.ink)
                        .child(msg_single),
                ),
        )
        .child(div().w(px(1.0)).h(px(12.0)).flex_none().bg(divider_col))
        .child(
            div()
                .id(SharedString::from(format!("ga-act-{}", aid)))
                .h_full()
                .px(px(8.0))
                .flex_none()
                .flex()
                .items_center()
                .text_size(px(11.0))
                .line_height(px(14.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_err { theme.alert } else { theme.ink })
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.focus_handle);
                    this.overview_spring.set_target(0.0);
                    this.state.trigger_global_alert(aid);
                    this.flush_effects(cx);
                    this.animate_camera_to_focus();
                    this.notify_state_changed(cx);
                }))
                .child(action_text),
        )
        .child(div().w(px(1.0)).h(px(12.0)).flex_none().bg(divider_col))
        .child(
            div()
                .id(SharedString::from(format!("ga-dis-{}", aid)))
                .w(px(22.0))
                .h_full()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .line_height(px(12.0))
                .text_color(theme.ink_muted)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(theme.ink))
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.focus_handle);
                    this.state.dismiss_global_alert(aid);
                    this.notify_state_changed(cx);
                }))
                .child("×"),
        )
        .into_any_element();

    #[cfg(feature = "test-harness")]
    {
        crate::test_probe::probe_layout(pill, |bounds, _clip, _window, cx| {
            if let Some(probe) = cx.try_global::<crate::test_probe::DesktopTestProbe>() {
                probe.record_footer_alert_bounds(bounds);
            }
        })
    }
    #[cfg(not(feature = "test-harness"))]
    pill
}
