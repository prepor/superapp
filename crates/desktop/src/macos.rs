#![allow(unexpected_cfgs)]

//! macOS native window and app-icon helpers:
//! - Installs the embedded Superapp v2 icon onto NSApplication (Dock & Cmd+Tab).
//! - Applies non-native borderless fullscreen over the active display's visible
//!   frame (zero window decorations, zero native macOS Spaces fullscreen transition).

#[cfg(target_os = "macos")]
const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon_512.png");

/// Sets the live Dock / Cmd+Tab icon from the embedded monochrome app icon PNG.
#[cfg(target_os = "macos")]
pub fn install_app_icon() {
    use cocoa::appkit::NSApp;
    use cocoa::base::{id, nil};
    use objc::{class, msg_send, sel, sel_impl};

    unsafe {
        let app: id = NSApp();
        if app == nil {
            return;
        }
        let data: id = msg_send![
            class!(NSData),
            dataWithBytes: ICON_PNG.as_ptr() as *const std::ffi::c_void
            length: ICON_PNG.len()
        ];
        if data == nil {
            return;
        }
        let image: id = msg_send![class!(NSImage), alloc];
        let image: id = msg_send![image, initWithData: data];
        if image != nil {
            let _: () = msg_send![app, setApplicationIconImage: image];
            let _: () = msg_send![image, release];
        }
    }
}

/// Converts the active GPUI window into non-native borderless fullscreen covering
/// the display's visible frame (below the macOS menu bar, no decorations).
#[cfg(target_os = "macos")]
pub fn configure_borderless_fullscreen() {
    use cocoa::appkit::{NSApp, NSScreen, NSWindowStyleMask};
    use cocoa::base::{NO, YES, id, nil};
    use cocoa::foundation::{NSArray, NSRect};
    use objc::{msg_send, sel, sel_impl};

    unsafe {
        let app: id = NSApp();
        if app == nil {
            return;
        }
        let windows: id = msg_send![app, windows];
        if windows == nil || NSArray::count(windows) == 0 {
            return;
        }
        let win: id = NSArray::objectAtIndex(windows, 0);
        if win == nil {
            return;
        }

        // Remove all titlebar / border decorations (borderless style mask = 0).
        let _: () = msg_send![win, setStyleMask: NSWindowStyleMask::NSBorderlessWindowMask];
        let _: () = msg_send![win, setHasShadow: NO];
        let _: () = msg_send![win, setMovable: NO];

        // Fill the screen's visible frame (non-native fullscreen, stays on same Space).
        let screen: id = msg_send![win, screen];
        let screen = if screen == nil {
            NSScreen::mainScreen(nil)
        } else {
            screen
        };
        if screen != nil {
            let visible: NSRect = msg_send![screen, visibleFrame];
            let _: () = msg_send![win, setFrame: visible display: YES];
        }
        let _: () = msg_send![win, makeKeyAndOrderFront: nil];
    }
}

#[cfg(not(target_os = "macos"))]
pub fn install_app_icon() {}

#[cfg(not(target_os = "macos"))]
pub fn configure_borderless_fullscreen() {}
