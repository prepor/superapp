//! Single-row Shared Footer bar (Focused Actions | Preview Actions | Global Alerts | `?` Help).

use gpui::{AnyElement, Context, FontWeight, SharedString, Window, div, point, prelude::*, px};
use superapp_core::{OverlayMode, PanelAction, Tone};

use crate::theme::{FONT_KEYCAP, FONT_MONO, Theme};

use super::{FOOTER_HEIGHT, SuperappShell};

impl SuperappShell {
    pub(super) fn render_footer(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let footer = self.cached_footer_snapshot();
        let focused_id = self.state.focused_panel_id();
        let preview_id = self.state.preview_panel_id();
        let show_preview_group = footer.has_preview && !footer.preview_actions.is_empty();

        div()
            .h(px(FOOTER_HEIGHT))
            .flex_none()
            .bg(theme.footer_bg)
            .border_t_1()
            .border_color(theme.border)
            .px(px(16.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(14.0))
            // Left: Focused Actions + (optional) Preview Actions — zero panel title duplication!
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden()
                    .children(footer.focused_actions.iter().enumerate().map(|(i, act)| {
                        render_footer_chip(format!("fa-{}", i), act, false, theme, {
                            let aid = act.id.clone();
                            cx.listener(move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                if let Some(pid) = focused_id {
                                    this.state.run_panel_action(pid, &aid);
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
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .ml(px(8.0))
                                .pl(px(12.0))
                                .border_l_1()
                                .border_color(theme.border)
                                .flex_none()
                                .child(
                                    div()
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
                                                if let Some(pid) = preview_id {
                                                    this.state.run_panel_action(pid, &aid);
                                                    this.flush_effects(cx);
                                                    this.animate_camera_to_focus();
                                                    this.notify_state_changed(cx);
                                                }
                                            })
                                        })
                                    },
                                )),
                        )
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
                    .children(footer.global_alerts.iter().map(|alert| {
                        let aid = alert.id;
                        let is_err = alert.tone == Tone::Alert;
                        div()
                            .id(SharedString::from(format!("ga-{}", aid)))
                            .h(px(26.0))
                            .pl(px(9.0))
                            .pr(px(5.0))
                            .rounded(px(6.0))
                            .bg(if is_err {
                                theme.alert_soft
                            } else {
                                theme.inset_bg
                            })
                            .border_1()
                            .border_color(if is_err {
                                theme.alert.opacity(0.45)
                            } else {
                                theme.border_focused
                            })
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .when(is_err, |d| {
                                d.child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .bg(theme.alert),
                                )
                            })
                            .child(
                                div()
                                    .max_w(px(260.0))
                                    .truncate()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_err { theme.alert } else { theme.ink })
                                    .child(alert.message.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("ga-act-{}", aid)))
                                    .h(px(18.0))
                                    .px(px(6.0))
                                    .rounded(px(4.0))
                                    .bg(if is_err { theme.alert } else { theme.ink })
                                    .flex()
                                    .items_center()
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.ink_inverse)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.85))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus_handle);
                                        this.overview_spring.set_target(0.0);
                                        this.state.trigger_global_alert(aid);
                                        this.flush_effects(cx);
                                        this.animate_camera_to_focus();
                                        this.notify_state_changed(cx);
                                    }))
                                    .child(alert.action_label.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("ga-dis-{}", aid)))
                                    .px(px(3.0))
                                    .text_size(px(11.0))
                                    .text_color(theme.ink_muted)
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(theme.ink))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus_handle);
                                        this.state.dismiss_global_alert(aid);
                                        this.notify_state_changed(cx);
                                    }))
                                    .child("×"),
                            )
                    }))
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
                                    false
                                } else {
                                    this.help_scroll.set_offset(point(px(0.0), px(0.0)));
                                    this.state.overlay = OverlayMode::Help;
                                    this.state.blur_all_list_filters(None)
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
            .into_any_element()
    }
}

fn render_footer_chip(
    id: String,
    act: &PanelAction,
    is_preview: bool,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    // Preview actions ONLY display an explicit Shift-prefixed `preview_shortcut`
    // (never fall back to the focused panel's unshifted shortcut!).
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
