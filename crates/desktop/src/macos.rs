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

/// Dispatches a real AppKit `NSEvent` (`NSEventTypeKeyDown`) directly to our primary
/// `GPUIView`'s `keyDown:` selector on the main thread.
///
/// Used by `--smoke-window` (Layer 4) to exercise the exact native macOS
/// `NSEvent -> PlatformInput::from_native -> SuperappShell::handle_key_down` pipeline
/// without requiring Accessibility permissions or disturbing other applications.
/// Caller MUST invoke this on the main thread when no GPUI `App` borrow is active.
#[cfg(target_os = "macos")]
pub fn dispatch_native_key_down(chars: &str, key_code: u16) -> bool {
    use cocoa::appkit::NSApp;
    use cocoa::base::{BOOL, NO, YES, id, nil};
    use cocoa::foundation::{NSPoint, NSString, NSUInteger};
    use objc::{class, msg_send, sel, sel_impl};

    unsafe {
        let is_main: BOOL = msg_send![class!(NSThread), isMainThread];
        if is_main != YES {
            return false;
        }
        let app: id = NSApp();
        if app == nil {
            return false;
        }
        let win = find_primary_gpui_window(app);
        if win == nil {
            return false;
        }
        let view = find_gpui_view(win);
        if view == nil {
            return false;
        }
        let win_num: isize = msg_send![win, windowNumber];
        let ns_chars = NSString::alloc(nil).init_str(chars);
        let ns_chars_unmod = NSString::alloc(nil).init_str(chars);
        const NS_EVENT_TYPE_KEY_DOWN: NSUInteger = 10;
        let location = NSPoint::new(0.0, 0.0);
        let flags: NSUInteger = 0;
        let timestamp: f64 = 0.0;
        let event: id = msg_send![
            class!(NSEvent),
            keyEventWithType: NS_EVENT_TYPE_KEY_DOWN
            location: location
            modifierFlags: flags
            timestamp: timestamp
            windowNumber: win_num
            context: nil
            characters: ns_chars
            charactersIgnoringModifiers: ns_chars_unmod
            isARepeat: NO
            keyCode: key_code
        ];
        let _: () = msg_send![ns_chars, release];
        let _: () = msg_send![ns_chars_unmod, release];
        if event == nil {
            return false;
        }
        let _: () = msg_send![view, keyDown: event];
        true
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

static PENDING_MAILTO: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn push_mailto_url(url: String) {
    if let Ok(mut guard) = PENDING_MAILTO.lock() {
        guard.push(url);
    }
}

pub fn drain_pending_mailto_urls() -> Vec<String> {
    PENDING_MAILTO
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default()
}

/// Registers an `NSAppleEventManager` handler for `kInternetEventClass` / `kAEGetURL`
/// so `mailto:` links opened via macOS launch straight into Superapp's composer.
#[cfg(target_os = "macos")]
pub fn install_mailto_url_handler() {
    use std::ffi::CStr;
    use std::os::raw::c_char;
    use std::sync::Once;

    use cocoa::base::{id, nil};
    use objc::declare::ClassDecl;
    use objc::runtime::{Class, Object, Sel};
    use objc::{class, msg_send, sel, sel_impl};

    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        extern "C" fn handle_get_url(
            _this: &Object,
            _cmd: Sel,
            event: id,
            _reply: id,
        ) {
            unsafe {
                if event == nil {
                    return;
                }
                const KEY_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
                let desc: id = msg_send![event, paramDescriptorForKeyword: KEY_DIRECT_OBJECT];
                if desc == nil {
                    return;
                }
                let ns_str: id = msg_send![desc, stringValue];
                if ns_str == nil {
                    return;
                }
                let cstr_ptr: *const c_char = msg_send![ns_str, UTF8String];
                if !cstr_ptr.is_null() {
                    let s = CStr::from_ptr(cstr_ptr).to_string_lossy().into_owned();
                    if s.to_ascii_lowercase().starts_with("mailto:") {
                        push_mailto_url(s);
                    }
                }
            }
        }

        let superclass = class!(NSObject);
        let cls: *const Class = if let Some(existing) = Class::get("SuperappMailtoHandler") {
            existing
        } else if let Some(mut decl) = ClassDecl::new("SuperappMailtoHandler", superclass) {
            decl.add_method(
                sel!(handleGetURLEvent:withReplyEvent:),
                handle_get_url as extern "C" fn(&Object, Sel, id, id),
            );
            decl.register()
        } else {
            return;
        };

        let handler: id = msg_send![cls, new];
        if handler == nil {
            return;
        }
        let mgr: id = msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        if mgr != nil {
            const K_INTERNET_EVENT_CLASS: u32 = u32::from_be_bytes(*b"GURL");
            const K_AE_GET_URL: u32 = u32::from_be_bytes(*b"GURL");
            let _: () = msg_send![
                mgr,
                setEventHandler: handler
                andSelector: sel!(handleGetURLEvent:withReplyEvent:)
                forEventClass: K_INTERNET_EVENT_CLASS
                andEventID: K_AE_GET_URL
            ];
        }
    });
}

/// Opens an external `http://` or `https://` URL in the user's default browser.
pub fn open_url_in_os(url: &str) {
    let ok = url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"));
    if !ok {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/open").arg(url).spawn();
    }
}

/// Opens a local file (e.g. sanitized browser HTML) in macOS.
pub fn open_file_in_os(path: &std::path::Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/open").arg(path).spawn();
    }
}

/// Opens a downloaded mail attachment safely on macOS:
/// uses a strict passive-document/media allowlist and stamps `com.apple.quarantine` before
/// opening; everything else (scripts, apps, archives, HTML/SVG, `.tool`, `.scptd`, `.mobileconfig`,
/// `.webloc`, `.dmg`, `.pkg`, `.zip`, `.jar`, extensionless binaries) is revealed in Finder (`open -R`).
pub fn open_attachment_safely(path: &std::path::Path) {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let safe_direct_open = matches!(
        ext.as_str(),
        "pdf"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "heic"
            | "heif"
            | "bmp"
            | "tif"
            | "tiff"
            | "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "xml"
            | "yaml"
            | "yml"
            | "rtf"
            | "epub"
            | "ics"
            | "vcf"
            | "mp4"
            | "m4v"
            | "mov"
            | "webm"
            | "mp3"
            | "m4a"
            | "aac"
            | "wav"
            | "flac"
            | "ogg"
            | "oga"
            | "opus"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "pages"
            | "numbers"
            | "key"
    );
    #[cfg(target_os = "macos")]
    {
        // Ensure Gatekeeper quarantine xattr is always present on attachment cache files.
        ensure_macos_quarantine_xattr(path);
        if safe_direct_open {
            let _ = std::process::Command::new("/usr/bin/open").arg(path).spawn();
        } else {
            let _ = std::process::Command::new("/usr/bin/open")
                .arg("-R")
                .arg(path)
                .spawn();
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, safe_direct_open);
    }
}

#[cfg(target_os = "macos")]
fn ensure_macos_quarantine_xattr(path: &std::path::Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let attr = c"com.apple.quarantine";
    let existing = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            attr.as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if existing <= 0 {
        let val = b"0081;00000000;Superapp;";
        unsafe {
            let _ = libc::setxattr(
                c_path.as_ptr(),
                attr.as_ptr(),
                val.as_ptr().cast(),
                val.len(),
                0,
                libc::XATTR_NOFOLLOW,
            );
        }
    }
}

/// Presents a native macOS file chooser on a background thread and returns the selected path.
pub fn pick_attachment_dialog() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "POSIX path of (choose file with prompt \"Attach file to email\")",
            ])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let path_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if path_str.is_empty() {
            None
        } else {
            Some(std::path::PathBuf::from(path_str))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(not(target_os = "macos"))]
pub fn install_app_icon() {}

#[cfg(not(target_os = "macos"))]
pub fn install_mailto_url_handler() {}

#[cfg(not(target_os = "macos"))]
pub fn configure_borderless_fullscreen() {}

#[cfg(not(target_os = "macos"))]
pub fn dispatch_native_key_down(_chars: &str, _key_code: u16) -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
pub fn is_control_key_currently_pressed() -> Option<bool> {
    None
}

/// Copies a sensitive secret (e.g. Device Sync pairing token) to the macOS pasteboard strictly
/// on the local host (`NSPasteboardContentsCurrentHostOnly` — disables Universal Clipboard /
/// Handoff) with `org.nspasteboard.ConcealedType` and `org.nspasteboard.TransientType` markers
/// (`docs/SYNC_SPEC.md` §3.4 & §7). Returns SHA-256 of the copied UTF-8 bytes so the caller can
/// conditionally clear the pasteboard after 60 seconds ONLY if unchanged.
#[cfg(target_os = "macos")]
pub fn copy_sensitive_local_only(text: &str) -> Result<Vec<u8>, String> {
    use cocoa::base::{BOOL, YES, id, nil};
    use cocoa::foundation::{NSString, NSUInteger};
    use objc::{class, msg_send, sel, sel_impl};

    let digest = superapp_storage::sync_meta::sha256_bytes(text.as_bytes()).to_vec();

    unsafe {
        let pb: id = msg_send![class!(NSPasteboard), generalPasteboard];
        if pb == nil {
            return Err("NSPasteboard.generalPasteboard unavailable".into());
        }
        // NSPasteboardContentsCurrentHostOnly = 1 << 0 (prevents Universal Clipboard sync).
        const CURRENT_HOST_ONLY: NSUInteger = 1;
        let _: isize = msg_send![pb, prepareForNewContentsWithOptions: CURRENT_HOST_ONLY];

        // Atomically populate a single NSPasteboardItem with UTF-8 text + ConcealedType +
        // TransientType BEFORE publishing via `writeObjects:`, eliminating any race window
        // where clipboard history managers observe the secret without Concealed/Transient flags!
        let item_alloc: id = msg_send![class!(NSPasteboardItem), alloc];
        let item: id = msg_send![item_alloc, init];
        let ns_str = NSString::alloc(nil).init_str(text);
        let uti_utf8 = NSString::alloc(nil).init_str("public.utf8-plain-text");
        let empty_data: id = msg_send![class!(NSData), data];
        let concealed = NSString::alloc(nil).init_str("org.nspasteboard.ConcealedType");
        let transient = NSString::alloc(nil).init_str("org.nspasteboard.TransientType");

        let ok_str: BOOL = msg_send![item, setString: ns_str forType: uti_utf8];
        let _: BOOL = msg_send![item, setData: empty_data forType: concealed];
        let _: BOOL = msg_send![item, setData: empty_data forType: transient];
        let items: id = msg_send![class!(NSArray), arrayWithObject: item];
        let ok_write: BOOL = msg_send![pb, writeObjects: items];

        let _: () = msg_send![item, release];
        let _: () = msg_send![ns_str, release];
        let _: () = msg_send![uti_utf8, release];
        let _: () = msg_send![concealed, release];
        let _: () = msg_send![transient, release];

        if ok_str != YES || ok_write != YES {
            return Err("NSPasteboard writeObjects: failed".into());
        }
    }

    Ok(digest)
}

/// Clears the macOS general pasteboard ONLY if its current UTF-8 text still hashes to
/// `expected_sha256` (so anything else the user copied since is never clobbered).
#[cfg(target_os = "macos")]
pub fn clear_clipboard_if_sha256_matches(expected_sha256: &[u8]) {
    use cocoa::base::{id, nil};
    use cocoa::foundation::NSString;
    use objc::{class, msg_send, sel, sel_impl};

    unsafe {
        let pb: id = msg_send![class!(NSPasteboard), generalPasteboard];
        if pb == nil {
            return;
        }
        let uti_utf8 = NSString::alloc(nil).init_str("public.utf8-plain-text");
        let current: id = msg_send![pb, stringForType: uti_utf8];
        let _: () = msg_send![uti_utf8, release];
        if current == nil {
            return;
        }
        let cstr: *const std::ffi::c_char = msg_send![current, UTF8String];
        if cstr.is_null() {
            return;
        }
        let bytes = std::ffi::CStr::from_ptr(cstr).to_bytes();
        let digest = superapp_storage::sync_meta::sha256_bytes(bytes);
        if digest.as_slice() == expected_sha256 {
            let _: isize = msg_send![pb, clearContents];
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn copy_sensitive_local_only(text: &str) -> Result<Vec<u8>, String> {
    Ok(superapp_storage::sync_meta::sha256_bytes(text.as_bytes()).to_vec())
}

#[cfg(not(target_os = "macos"))]
pub fn clear_clipboard_if_sha256_matches(_expected_sha256: &[u8]) {}

/// Phase of a native macOS trackpad pinch-to-zoom (`magnifyWithEvent:`) gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacPinchPhase {
    Began,
    Changed,
    Ended,
    Cancelled,
}

/// Kind of native macOS magnification gesture received on `GPUIView`.
#[derive(Clone, Copy, Debug)]
pub enum MacPinchKind {
    /// Continuous two-finger pinch (`NSEvent.magnification`, positive = zoom in).
    Magnify { magnification: f32, phase: MacPinchPhase },
    /// Two-finger double-tap (`smartMagnifyWithEvent:`) toggling Fit <-> 200%.
    SmartToggle,
}

/// Native macOS pinch gesture event in GPUI top-left window pixel coordinates.
#[derive(Clone, Copy, Debug)]
pub struct MacPinchEvent {
    pub x: f32,
    pub y: f32,
    pub kind: MacPinchKind,
}

#[cfg(target_os = "macos")]
static PINCH_TX: std::sync::Mutex<Option<smol::channel::Sender<MacPinchEvent>>> =
    std::sync::Mutex::new(None);

/// Installs `magnifyWithEvent:` and `smartMagnifyWithEvent:` onto `GPUIView` (once) and returns a
/// bounded async receiver delivering native trackpad pinch gestures at 120 FPS with zero polling.
#[cfg(target_os = "macos")]
pub fn install_pinch_gesture_handler() -> smol::channel::Receiver<MacPinchEvent> {
    use std::os::raw::c_char;
    use std::sync::Once;

    use cocoa::base::{BOOL, id, nil};
    use cocoa::foundation::{NSPoint, NSRect, NSUInteger};
    use objc::runtime::{Class, Imp, Object, Sel};
    use objc::{msg_send, sel, sel_impl};

    unsafe extern "C" {
        fn class_addMethod(
            cls: *mut Class,
            name: Sel,
            imp: Imp,
            types: *const c_char,
        ) -> BOOL;
    }

    let (tx, rx) = smol::channel::bounded(256);
    if let Ok(mut guard) = PINCH_TX.lock() {
        *guard = Some(tx);
    }

    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        unsafe fn push_event(this: &Object, event: id, kind: MacPinchKind) {
            if event == nil {
                return;
            }
            let win: id = unsafe { msg_send![this, window] };
            if win == nil {
                return;
            }
            let is_key: BOOL = unsafe { msg_send![win, isKeyWindow] };
            if is_key != cocoa::base::YES {
                return;
            }
            let loc: NSPoint = unsafe { msg_send![event, locationInWindow] };
            let bounds: NSRect = unsafe { msg_send![this, bounds] };
            let x = loc.x as f32;
            let y = (bounds.size.height - loc.y) as f32;
            if !x.is_finite() || !y.is_finite() {
                return;
            }
            if let Ok(guard) = PINCH_TX.lock()
                && let Some(ref tx) = *guard
            {
                let _ = tx.try_send(MacPinchEvent { x, y, kind });
            }
        }

        extern "C" fn handle_magnify(this: &Object, _cmd: Sel, event: id) {
            unsafe {
                if event == nil {
                    return;
                }
                let mag: f64 = msg_send![event, magnification];
                if !mag.is_finite() {
                    return;
                }
                let raw_phase: NSUInteger = msg_send![event, phase];
                let phase = if (raw_phase & (1 << 0)) != 0 {
                    MacPinchPhase::Began
                } else if (raw_phase & (1 << 3)) != 0 {
                    MacPinchPhase::Ended
                } else if (raw_phase & (1 << 4)) != 0 {
                    MacPinchPhase::Cancelled
                } else {
                    MacPinchPhase::Changed
                };
                push_event(
                    this,
                    event,
                    MacPinchKind::Magnify {
                        magnification: mag as f32,
                        phase,
                    },
                );
            }
        }

        extern "C" fn handle_smart_magnify(this: &Object, _cmd: Sel, event: id) {
            unsafe {
                push_event(this, event, MacPinchKind::SmartToggle);
            }
        }

        if let Some(cls) = Class::get("GPUIView") {
            let cls_mut = cls as *const Class as *mut Class;
            let types = c"v@:@".as_ptr();
            let mag_imp: Imp = std::mem::transmute::<extern "C" fn(&Object, Sel, id), Imp>(
                handle_magnify,
            );
            let smart_imp: Imp = std::mem::transmute::<extern "C" fn(&Object, Sel, id), Imp>(
                handle_smart_magnify,
            );
            let _ = class_addMethod(cls_mut, sel!(magnifyWithEvent:), mag_imp, types);
            let _ = class_addMethod(cls_mut, sel!(smartMagnifyWithEvent:), smart_imp, types);
        }
    });

    rx
}

#[cfg(not(target_os = "macos"))]
pub fn install_pinch_gesture_handler() -> smol::channel::Receiver<MacPinchEvent> {
    let (_tx, rx) = smol::channel::bounded(1);
    rx
}
