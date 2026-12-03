//! Superapp v2 Desktop Shell (GPUI).
//!
//! - Borderless non-native fullscreen over the active display's visible frame
//! - Custom monochrome Spatial Cascade Dock/Cmd+Tab application icon
//! - `--headless` deterministic E2E verification suite (no window required)
//! - `--bench-overview`, `--bench-sidebar`, and `SUPERAPP_PERF=1` frame-budget profiling

mod list_widget;
mod macos;
mod overlays;
mod overview;
mod render_ui;
mod scaled;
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

    let bench_overview = std::env::args().any(|a| a == "--bench-overview");
    let bench_sidebar = std::env::args().any(|a| a == "--bench-sidebar");
    let perf_log = bench_overview || bench_sidebar || std::env::var("SUPERAPP_PERF").is_ok();

    Application::new().run(move |cx: &mut App| {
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
            |window, cx| {
                cx.new(|cx| {
                    SuperappShell::new_with_options(
                        window,
                        cx,
                        bench_overview,
                        bench_sidebar,
                        perf_log,
                    )
                })
            },
        )
        .expect("failed to open superapp v2 window");

        macos::configure_borderless_fullscreen();
        cx.activate(true);
    });
}
