//! Superapp v2 Desktop Prototype (GPUI).
//!
//! - Borderless non-native fullscreen over the active display's visible frame
//! - Custom monochrome Dock/Cmd+Tab application icon
//! - `--headless` mode running deterministic E2E verification without a window

mod list_widget;
mod macos;
mod overlays;
mod overview;
mod render_ui;
mod selectable;
mod shell;
mod theme;

use gpui::{
    App, Application, Bounds, WindowBounds, WindowDecorations, WindowOptions, prelude::*, px, size,
};

use crate::shell::SuperappShell;

fn main() {
    if std::env::args().any(|a| a == "--headless") {
        match superapp_core::run_builtin_headless_suite() {
            Ok(report) => {
                for line in report {
                    println!("{}", line);
                }
                std::process::exit(0);
            }
            Err(err) => {
                eprintln!("HEADLESS FAIL: {}", err);
                std::process::exit(1);
            }
        }
    }

    Application::new().run(|cx: &mut App| {
        macos::install_app_icon();

        let initial_bounds = cx
            .primary_display()
            .map(|d| d.bounds())
            .unwrap_or_else(|| Bounds::centered(None, size(px(1440.0), px(900.0)), cx));

        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(initial_bounds)),
                titlebar: None,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| SuperappShell::new(window, cx)),
        )
        .expect("failed to open superapp v2 window");

        macos::configure_borderless_fullscreen();
        cx.activate(true);
    });
}
