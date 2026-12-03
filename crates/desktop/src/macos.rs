#![allow(unexpected_cfgs)]

//! macOS native window and app-icon helpers:
//! - Installs the embedded Superapp v2 icon onto NSApplication (Dock & Cmd+Tab).
//! - Applies non-native borderless fullscreen over the active display's visible
//!   frame (zero decorations, zero Spaces transition) and safely re-locates and
//!   restores `firstResponder` to `GPUIView` after `setStyleMask:`.
//! - Exposes `is_control_key_currently_pressed()` as a live modifier failsafe for `Ctrl+Tab`.

#[cfg(target_os = "macos")]
const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon_512.png");

/// Sets the live Dock / Cmd+Tab icon from the embedded monochrome app icon PNG.
#[cfg(target_os = "macos")]
pub fn install_app_icon() {
    use cocoa::appkit::NSApp;
    use cocoa::base::{BOOL, YES, id, nil};
    use objc::{class, msg_send, sel, sel_impl};

    unsafe {
        let is_main: BOOL = msg_send![class!(NSThread), isMainThread];
        debug_assert!(is_main == YES, "install_app_icon must run on main thread");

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

#[cfg(target_os = "macos")]
unsafe fn find_primary_gpui_window(app: cocoa::base::id) -> cocoa::base::id {
    use cocoa::base::{BOOL, YES, id, nil};
    use cocoa::foundation::NSArray;
    use objc::{msg_send, sel, sel_impl};

    let gpui_win_cls = objc::runtime::Class::get("GPUIWindow");

    unsafe {
        let key_win: id = msg_send![app, keyWindow];
        if key_win != nil {
            if let Some(cls) = gpui_win_cls {
                let is_gpui: BOOL = msg_send![key_win, isKindOfClass: cls];
                if is_gpui == YES {
                    return key_win;
                }
            } else {
                return key_win;
            }
        }

        let main_win: id = msg_send![app, mainWindow];
        if main_win != nil {
            if let Some(cls) = gpui_win_cls {
                let is_gpui: BOOL = msg_send![main_win, isKindOfClass: cls];
                if is_gpui == YES {
                    return main_win;
                }
            } else {
                return main_win;
            }
        }

        let windows: id = msg_send![app, windows];
        if windows == nil {
            return nil;
        }
        let count = NSArray::count(windows);
        if count == 0 {
            return nil;
        }
        if let Some(cls) = gpui_win_cls {
            for idx in 0..count {
                let w: id = NSArray::objectAtIndex(windows, idx);
                if w != nil {
                    let is_gpui: BOOL = msg_send![w, isKindOfClass: cls];
                    if is_gpui == YES {
                        return w;
                    }
                }
            }
            return nil;
        }
        NSArray::objectAtIndex(windows, 0)
    }
}

#[cfg(target_os = "macos")]
unsafe fn find_gpui_view(win: cocoa::base::id) -> cocoa::base::id {
    use cocoa::base::{BOOL, YES, id, nil};
    use cocoa::foundation::NSArray;
    use objc::{msg_send, sel, sel_impl};

    unsafe {
        let content_view: id = msg_send![win, contentView];
        if content_view == nil {
            return nil;
        }
        let gpui_view_cls = objc::runtime::Class::get("GPUIView");
        if let Some(cls) = gpui_view_cls {
            let is_self: BOOL = msg_send![content_view, isKindOfClass: cls];
            if is_self == YES {
                return content_view;
            }
        }
        let subviews: id = msg_send![content_view, subviews];
        if subviews == nil {
            return nil;
        }
        let count = NSArray::count(subviews);
        if count == 0 {
            return nil;
        }
        if let Some(cls) = gpui_view_cls {
            for idx in 0..count {
                let sub: id = NSArray::objectAtIndex(subviews, idx);
                if sub != nil {
                    let is_gpui: BOOL = msg_send![sub, isKindOfClass: cls];
                    if is_gpui == YES {
                        return sub;
                    }
                }
            }
            return nil;
        }
        NSArray::objectAtIndex(subviews, 0)
    }
}

/// Converts the active GPUI window into non-native borderless fullscreen covering
/// the display's visible frame (below the macOS menu bar, no decorations).
#[cfg(target_os = "macos")]
pub fn configure_borderless_fullscreen() {
    use cocoa::appkit::{NSApp, NSScreen, NSWindowStyleMask};
    use cocoa::base::{BOOL, NO, YES, id, nil};
    use cocoa::foundation::NSRect;
    use objc::{class, msg_send, sel, sel_impl};

    unsafe {
        let is_main: BOOL = msg_send![class!(NSThread), isMainThread];
        debug_assert!(
            is_main == YES,
            "configure_borderless_fullscreen must run on main thread"
        );

        let app: id = NSApp();
        if app == nil {
            return;
        }
        let win = find_primary_gpui_window(app);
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

        // Re-locate live `GPUIView` AFTER `setStyleMask:` (never hold an unretained
        // responder pointer across AppKit frame view teardown!) and restore firstResponder
        // so `flagsChanged:` and `keyUp:` keep delivering cleanly.
        let target_responder = find_gpui_view(win);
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
    use cocoa::foundation::NSUInteger;
    use objc::{class, msg_send, sel, sel_impl};

    unsafe {
        let raw_flags: NSUInteger = msg_send![class!(NSEvent), modifierFlags];
        Some(
            NSEventModifierFlags::from_bits_truncate(raw_flags as u64)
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
