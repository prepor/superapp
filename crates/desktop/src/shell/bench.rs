//! Automated Overview zoom and Sidebar slide benchmark drivers (`--bench-overview`, `--bench-sidebar`).

use std::time::Duration;

use gpui::Context;

use super::SuperappShell;

pub(super) fn spawn_overview_bench(cx: &mut Context<SuperappShell>) {
    cx.spawn(async move |this, cx| {
        // Warm up initial window + frame
        cx.background_executor()
            .timer(Duration::from_millis(350))
            .await;
        let _ = this.update(cx, |shell, cx| {
            shell.trigger_overview_toggle(true);
            shell.notify_ui_only_changed(cx);
        });
        cx.background_executor()
            .timer(Duration::from_millis(800))
            .await;
        let _ = this.update(cx, |shell, cx| {
            shell.trigger_overview_toggle(false);
            shell.notify_ui_only_changed(cx);
        });
        cx.background_executor()
            .timer(Duration::from_millis(800))
            .await;
        // Second cycle (warm cache measurement)
        let _ = this.update(cx, |shell, cx| {
            shell.trigger_overview_toggle(true);
            shell.notify_ui_only_changed(cx);
        });
        cx.background_executor()
            .timer(Duration::from_millis(800))
            .await;
        let _ = this.update(cx, |shell, cx| {
            shell.trigger_overview_toggle(false);
            shell.notify_ui_only_changed(cx);
        });
        cx.background_executor()
            .timer(Duration::from_millis(800))
            .await;
        let _ = this.update(cx, |_shell, cx| {
            cx.quit();
        });
    })
    .detach();
}

pub(super) fn spawn_sidebar_bench(cx: &mut Context<SuperappShell>) {
    cx.spawn(async move |this, cx| {
        cx.background_executor()
            .timer(Duration::from_millis(350))
            .await;
        // Cycle 1: Locus 1 (Inbox + Thread preview)
        let _ = this.update(cx, |shell, cx| {
            shell.state.toggle_sidebar();
            shell.animate_camera_to_focus();
            shell.notify_state_changed(cx);
        });
        cx.background_executor()
            .timer(Duration::from_millis(650))
            .await;
        let _ = this.update(cx, |shell, cx| {
            shell.state.toggle_sidebar();
            shell.animate_camera_to_focus();
            shell.notify_state_changed(cx);
        });
        cx.background_executor()
            .timer(Duration::from_millis(650))
            .await;
        // Cycle 2: Locus 2 (3 panels scrolling + adapting)
        let _ = this.update(cx, |shell, cx| {
            shell.state.switch_locus_index(1);
            shell.snap_camera_to_active_locus();
            shell.notify_state_changed(cx);
        });
        cx.background_executor()
            .timer(Duration::from_millis(200))
            .await;
        let _ = this.update(cx, |shell, cx| {
            shell.state.toggle_sidebar();
            shell.animate_camera_to_focus();
            shell.notify_state_changed(cx);
        });
        cx.background_executor()
            .timer(Duration::from_millis(650))
            .await;
        let _ = this.update(cx, |shell, cx| {
            shell.state.toggle_sidebar();
            shell.animate_camera_to_focus();
            shell.notify_state_changed(cx);
        });
        cx.background_executor()
            .timer(Duration::from_millis(650))
            .await;
        let _ = this.update(cx, |_shell, cx| {
            cx.quit();
        });
    })
    .detach();
}
