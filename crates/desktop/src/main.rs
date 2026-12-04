//! Superapp v2 Desktop Shell binary entry point (GPUI).
//!
//! - Borderless non-native fullscreen over the active display's visible frame
//! - Custom monochrome Spatial Cascade Dock/Cmd+Tab application icon
//! - `--headless` deterministic E2E verification suite (no window required)
//! - `--smoke-window` brief native Metal + CoreText smoke check (exits <3s)
//! - `--bench-overview`, `--bench-sidebar`, and `SUPERAPP_PERF=1` frame-budget profiling

use gpui::{
    App, Application, Bounds, WindowBounds, WindowDecorations, WindowOptions, prelude::*, px, size,
};

use superapp_desktop::{SuperappShell, macos};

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

    let smoke_window = std::env::args().any(|a| a == "--smoke-window");
    let bench_overview = std::env::args().any(|a| a == "--bench-overview");
    let bench_sidebar = std::env::args().any(|a| a == "--bench-sidebar");
    let perf_log = bench_overview || bench_sidebar || std::env::var("SUPERAPP_PERF").is_ok();

    if !smoke_window {
        for arg in std::env::args().skip(1) {
            if arg.to_ascii_lowercase().starts_with("mailto:") {
                macos::push_mailto_url(arg);
            }
        }
    }

    Application::new().run(move |cx: &mut App| {
        if smoke_window {
            let bounds = Bounds::centered(None, size(px(960.0), px(640.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    window_decorations: Some(WindowDecorations::Client),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| superapp_desktop::shell::smoke::build_smoke_shell(window, cx)),
            )
            .expect("failed to open superapp v2 smoke window");
            cx.activate(true);
            return;
        }

        macos::install_app_icon();
        macos::install_mailto_url_handler();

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
