#![allow(unexpected_cfgs)]

//! macOS native window and app-icon helpers:
//! - Installs the embedded Superapp v2 icon onto NSApplication (Dock & Cmd+Tab).
//! - Applies non-native borderless fullscreen over the active display's visible
//!   frame (zero decorations, zero Spaces transition) and restores `firstResponder`
//!   to `GPUIView` so `flagsChanged:` never drops after `setStyleMask:`.
//! - Exposes `is_control_key_currently_pressed()` as a live modifier failsafe for `Ctrl+Tab`.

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
    use cocoa::base::{BOOL, NO, YES, id, nil};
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

        // Preserve GPUIView as firstResponder across `setStyleMask:`!
        // AppKit's `-[NSWindow setStyleMask:NSBorderlessWindowMask]` rebuilds the
        // window frame and silently resets `firstResponder` back to the NSWindow,
        // which prevents `flagsChanged:` (Ctrl press/release) and `keyUp:` from
        // reaching GPUIView.
        let prev_fr: id = msg_send![win, firstResponder];
        let content_view: id = msg_send![win, contentView];
        let target_responder: id = if prev_fr != nil && prev_fr != win {
            prev_fr
        } else if content_view != nil {
            let subviews: id = msg_send![content_view, subviews];
            if subviews != nil && NSArray::count(subviews) > 0 {
                NSArray::objectAtIndex(subviews, 0)
            } else {
                nil
            }
        } else {
            nil
        };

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
        if target_responder != nil {
            let _: BOOL = msg_send![win, makeFirstResponder: target_responder];
        }
    }
}

/// Queries live macOS modifier flags (`+[NSEvent modifierFlags]`) to check whether
/// the Control key is physically held down right now.
#[cfg(target_os = "macos")]
pub fn is_control_key_currently_pressed() -> Option<bool> {
    use cocoa::appkit::NSEventModifierFlags;
    use objc::{class, msg_send, sel, sel_impl};

    unsafe {
        let raw_flags: u64 = msg_send![class!(NSEvent), modifierFlags];
        Some(
            NSEventModifierFlags::from_bits_truncate(raw_flags)
                .contains(NSEventModifierFlags::NSControlKeyMask),
        )
    }
}

#[cfg(not(target_os = "macos"))]
pub fn install_app_icon() {}

#[cfg(not(target_os = "macos"))]
pub fn configure_borderless_fullscreen() {}

#[cfg(not(target_os = "macos"))]
pub fn is_control_key_currently_pressed() -> Option<bool> {
    None
}
