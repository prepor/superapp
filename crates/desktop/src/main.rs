//! Superapp v2 Desktop UI Prototype (GPUI).

mod list_widget;
mod overlays;
mod render_ui;
mod selectable;
mod shell;
mod theme;

use gpui::{
    App, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, prelude::*, px,
    size,
};

use crate::shell::SuperappShell;

fn main() {
    Application::new().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1440.0), px(900.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("superapp v2".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.0), px(15.0))),
                }),
                window_min_size: Some(size(px(880.0), px(580.0))),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| SuperappShell::new(window, cx)),
        )
        .expect("failed to open superapp v2 window");

        cx.activate(true);
    });
}
