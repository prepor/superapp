#![allow(unexpected_cfgs)]

//! Native GPU-safe inline `<video>` and `<audio>` playback coordinator for macOS GPUI (`DocBlock::Media`).
//!
//! Architecture & safety guarantees (`docs/RSS_SPEC.md` §5.3):
//! - **Zero `AVPlayerLayer` / floating `NSView` overlays**: macOS `AVPlayer` + `AVPlayerItemVideoOutput`
//!   extracts `kCVPixelBufferPixelFormatType_32BGRA` frames directly into `Arc<gpui::RenderImage>`
//!   (native GPUI BGRA layout — zero channel swap!), so `ScaledSubtree` scales live video cleanly
//!   at 120 FPS during `⌘0` Overview zoom without clipping or z-order bugs.
//! - **VRAM leak-free**: every replaced or released `Arc<RenderImage>` is returned to `SuperappShell`
//!   to be evicted from GPUI's `SpriteAtlas` via deferred `cx.drop_image(img, None)`.
//! - **Zero prefetch before Play**: no `AVPlayer` is instantiated until the user clicks Play / presses `Y`
//!   (or a clip is `autoplay && muted` and >=50% visible inside the actual scroll viewport).
//! - **End-to-end SSRF protection**: every media URL is routed through the shared local loopback
//!   `GuardedMediaProxy` (`superapp_rich_html::media_proxy`), which DNS-pins EVERY connection and
//!   redirect hop (blocking DNS rebinding, private/loopback/metadata redirects, and unguardable
//!   HLS/DASH playlists) before `AVPlayer` fetches any bytes.
//! - **Strict resource bounds**: max **3** concurrent active players (non-interactive silent autoplay
//!   NEVER evicts an interactive or playing slot; LRU eviction preserves `resume_at_ms`),
//!   strict one-at-a-time interactive playback lock (never pausing silent autoplay loops),
//!   immediate native decoder release on EVERY pause / off-screen scroll / Overview / locus-switch /
//!   window-blur (0% idle CPU the instant nothing is playing).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use gpui::{Global, RenderImage};
use superapp_core::{MediaKind, PanelId};

const MAX_ACTIVE_PLAYERS: usize = 3;
const MAX_VIDEO_FRAME_WIDTH: usize = 1280;
const MAX_VIDEO_FRAME_HEIGHT: usize = 720;

/// Per-App frame visibility collector populated during GPUI `prepaint` by `render_media_block`
/// whenever a media element intersects `window.content_mask().bounds` by at least 50% in both axes.
#[derive(Default)]
pub struct MediaVisibilityGlobal {
    pub visible: RefCell<HashSet<MediaKey>>,
}

impl Global for MediaVisibilityGlobal {}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MediaKey {
    pub panel_id: PanelId,
    pub media_id: String,
}

impl MediaKey {
    pub fn new(panel_id: PanelId, media_id: impl Into<String>) -> Self {
        Self {
            panel_id,
            media_id: media_id.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaStatus {
    Idle,
    Loading,
    Playing,
    Paused,
    Ended,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct MediaSpec {
    pub key: MediaKey,
    pub kind: MediaKind,
    pub src_url: String,
    pub muted: bool,
    pub looping: bool,
    pub autoplay: bool,
}

#[derive(Clone, Debug)]
pub struct MediaViewSnapshot {
    pub status: MediaStatus,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub muted: bool,
    pub frame: Option<Arc<RenderImage>>,
}

impl Default for MediaViewSnapshot {
    fn default() -> Self {
        Self {
            status: MediaStatus::Idle,
            position_ms: 0,
            duration_ms: None,
            muted: false,
            frame: None,
        }
    }
}

/// Validates `url` through the shared SSRF-guarded local Range proxy (DNS-pinned across EVERY
/// redirect hop, blocking private/loopback/metadata/HLS/DASH) and returns a guarded `127.0.0.1`
/// loopback stream URL with a 128-bit random capability token for `AVPlayer`.
pub fn prepare_guarded_media_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Empty media URL".into());
    }
    let parsed = superapp_rich_html::html::policy::sanitize_media_url(trimmed, None)
        .ok_or_else(|| "Unsupported or unsafe media URL scheme".to_string())?;
    let proxy = superapp_rich_html::media_proxy::GuardedMediaProxy::global()
        .map_err(|e| format!("Media proxy unavailable: {e}"))?;
    proxy
        .prepare_stream_url_blocking(&parsed)
        .map_err(|e| format!("Blocked media URL: {e}"))
}

pub fn format_media_time(ms: u64) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

#[cfg(target_os = "macos")]
mod avf {
    use std::ffi::c_void;
    use std::sync::Arc;

    use cocoa::base::{BOOL, NO, YES, id, nil};
    use cocoa::foundation::NSString;
    use gpui::RenderImage;
    use objc::rc::autoreleasepool;
    use objc::{class, msg_send, sel, sel_impl};
    use smallvec::smallvec;

    use super::{MAX_VIDEO_FRAME_HEIGHT, MAX_VIDEO_FRAME_WIDTH};

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    struct CMTime {
        value: i64,
        timescale: i32,
        flags: u32,
        epoch: i64,
    }

    unsafe impl objc::Encode for CMTime {
        fn encode() -> objc::Encoding {
            unsafe { objc::Encoding::from_str("{?=qiIq}") }
        }
    }

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVURLAssetReferenceRestrictionsKey: id;
    }

    #[link(name = "CoreMedia", kind = "framework")]
    unsafe extern "C" {
        fn CMTimeMakeWithSeconds(seconds: f64, preferred_timescale: i32) -> CMTime;
        fn CMTimeGetSeconds(time: CMTime) -> f64;
    }

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        static kCVPixelBufferPixelFormatTypeKey: id;
        fn CVPixelBufferLockBaseAddress(pixel_buffer: *mut c_void, lock_flags: u64) -> i32;
        fn CVPixelBufferUnlockBaseAddress(pixel_buffer: *mut c_void, unlock_flags: u64) -> i32;
        fn CVPixelBufferGetWidth(pixel_buffer: *mut c_void) -> usize;
        fn CVPixelBufferGetHeight(pixel_buffer: *mut c_void) -> usize;
        fn CVPixelBufferGetBytesPerRow(pixel_buffer: *mut c_void) -> usize;
        fn CVPixelBufferGetBaseAddress(pixel_buffer: *mut c_void) -> *const u8;
        fn CVPixelBufferRelease(pixel_buffer: *mut c_void);
    }

    const K_CV_PIXEL_FORMAT_32_BGRA: u32 = 0x4247_5241; // 'BGRA'
    const K_CV_PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 1;
    const AV_PLAYER_ITEM_STATUS_READY_TO_PLAY: isize = 1;
    const AV_PLAYER_ITEM_STATUS_FAILED: isize = 2;
    const AV_PLAYER_ACTION_AT_ITEM_END_PAUSE: isize = 1;
    /// `AVAssetReferenceRestrictionForbidAll` (`AVAsset.h`): forbids ALL external references inside
    /// container files (e.g. QuickTime `.mov` `rmra`/`rdrf` URL references), guaranteeing AVFoundation
    /// can NEVER bypass the SSRF-guarded loopback media proxy!
    const AV_ASSET_REFERENCE_RESTRICTION_FORBID_ALL: usize = 0xFFFF;

    pub struct NativeAvPlayer {
        player: id,
        item: id,
        asset: id,
        video_output: id, // nil for audio-only
        has_video: bool,
    }

    impl NativeAvPlayer {
        pub fn new(url: &str, is_video: bool, muted: bool, resume_at_ms: u64) -> Result<Self, String> {
            autoreleasepool(|| unsafe {
                let ns_str = NSString::alloc(nil).init_str(url);
                if ns_str == nil {
                    return Err("Failed to allocate NSString for media URL".into());
                }
                let ns_url: id = msg_send![class!(NSURL), URLWithString: ns_str];
                let _: () = msg_send![ns_str, release];
                if ns_url == nil {
                    return Err("Invalid media URL".into());
                }

                let restrict_num: id = msg_send![
                    class!(NSNumber),
                    numberWithUnsignedInteger: AV_ASSET_REFERENCE_RESTRICTION_FORBID_ALL
                ];
                let asset_opts: id = msg_send![
                    class!(NSDictionary),
                    dictionaryWithObject: restrict_num
                    forKey: AVURLAssetReferenceRestrictionsKey
                ];
                let asset: id = msg_send![
                    class!(AVURLAsset),
                    URLAssetWithURL: ns_url
                    options: asset_opts
                ];
                if asset == nil {
                    return Err("Failed to create restricted AVURLAsset".into());
                }
                let _: id = msg_send![asset, retain];

                let item: id = msg_send![class!(AVPlayerItem), playerItemWithAsset: asset];
                if item == nil {
                    let _: () = msg_send![asset, release];
                    return Err("Failed to create AVPlayerItem".into());
                }
                let _: id = msg_send![item, retain];

                let mut video_output: id = nil;
                if is_video {
                    let fmt_num: id =
                        msg_send![class!(NSNumber), numberWithUnsignedInt: K_CV_PIXEL_FORMAT_32_BGRA];
                    let attrs: id = msg_send![
                        class!(NSDictionary),
                        dictionaryWithObject: fmt_num
                        forKey: kCVPixelBufferPixelFormatTypeKey
                    ];
                    let alloc_out: id = msg_send![class!(AVPlayerItemVideoOutput), alloc];
                    video_output = msg_send![alloc_out, initWithPixelBufferAttributes: attrs];
                    if video_output != nil {
                        let _: () = msg_send![item, addOutput: video_output];
                    }
                }

                let player: id = msg_send![class!(AVPlayer), playerWithPlayerItem: item];
                if player == nil {
                    if video_output != nil {
                        let _: () = msg_send![video_output, release];
                    }
                    let _: () = msg_send![item, release];
                    let _: () = msg_send![asset, release];
                    return Err("Failed to create AVPlayer".into());
                }
                let _: id = msg_send![player, retain];
                let _: () = msg_send![player, setActionAtItemEnd: AV_PLAYER_ACTION_AT_ITEM_END_PAUSE];
                let _: () = msg_send![player, setMuted: if muted { YES } else { NO }];

                let inst = Self {
                    player,
                    item,
                    asset,
                    video_output,
                    has_video: is_video && video_output != nil,
                };
                if resume_at_ms > 0 {
                    inst.seek_to_ms(resume_at_ms);
                }
                Ok(inst)
            })
        }

        #[cfg(test)]
        pub fn reference_restrictions(&self) -> usize {
            autoreleasepool(|| unsafe {
                if self.asset == nil {
                    0
                } else {
                    msg_send![self.asset, referenceRestrictions]
                }
            })
        }

        pub fn play(&self) {
            autoreleasepool(|| unsafe {
                if self.player != nil {
                    let _: () = msg_send![self.player, play];
                }
            });
        }

        pub fn pause(&self) {
            autoreleasepool(|| unsafe {
                if self.player != nil {
                    let _: () = msg_send![self.player, pause];
                }
            });
        }

        pub fn set_muted(&self, muted: bool) {
            autoreleasepool(|| unsafe {
                if self.player != nil {
                    let _: () = msg_send![self.player, setMuted: if muted { YES } else { NO }];
                }
            });
        }

        pub fn seek_to_ms(&self, ms: u64) {
            autoreleasepool(|| unsafe {
                if self.player != nil {
                    let t = CMTimeMakeWithSeconds(ms as f64 / 1000.0, 600);
                    let _: () = msg_send![self.player, seekToTime: t];
                }
            });
        }

        /// Returns `(ready, failed_error, position_ms, duration_ms, is_rate_playing)`.
        pub fn poll_status(&self) -> (bool, Option<String>, u64, Option<u64>, bool) {
            autoreleasepool(|| unsafe {
                if self.player == nil || self.item == nil {
                    return (false, Some("Media player released".into()), 0, None, false);
                }
                let item_status: isize = msg_send![self.item, status];
                if item_status == AV_PLAYER_ITEM_STATUS_FAILED {
                    let err: id = msg_send![self.item, error];
                    let msg = if err != nil {
                        let desc: id = msg_send![err, localizedDescription];
                        if desc != nil {
                            let cstr: *const std::os::raw::c_char = msg_send![desc, UTF8String];
                            if !cstr.is_null() {
                                std::ffi::CStr::from_ptr(cstr)
                                    .to_string_lossy()
                                    .into_owned()
                            } else {
                                "Playback failed".into()
                            }
                        } else {
                            "Playback failed".into()
                        }
                    } else {
                        "Unsupported media format".into()
                    };
                    return (false, Some(msg), 0, None, false);
                }

                let ready = item_status == AV_PLAYER_ITEM_STATUS_READY_TO_PLAY;
                let cur: CMTime = msg_send![self.player, currentTime];
                let cur_secs = CMTimeGetSeconds(cur);
                let pos_ms = if cur_secs.is_finite() && cur_secs >= 0.0 {
                    (cur_secs * 1000.0) as u64
                } else {
                    0
                };

                let dur: CMTime = msg_send![self.item, duration];
                let dur_secs = CMTimeGetSeconds(dur);
                let dur_ms = if dur_secs.is_finite() && dur_secs > 0.01 {
                    Some((dur_secs * 1000.0) as u64)
                } else {
                    None
                };

                let rate: f32 = msg_send![self.player, rate];
                (ready, None, pos_ms, dur_ms, rate > 0.01)
            })
        }

        /// Copies the latest decoded BGRA frame from `AVPlayerItemVideoOutput` into a GPUI
        /// `Arc<RenderImage>` if a new frame is ready at the player's current playback timestamp.
        pub fn copy_current_frame(&self) -> Option<Arc<RenderImage>> {
            if !self.has_video || self.player == nil || self.video_output == nil {
                return None;
            }
            autoreleasepool(|| unsafe {
                let cur: CMTime = msg_send![self.player, currentTime];
                let has_new: BOOL = msg_send![self.video_output, hasNewPixelBufferForItemTime: cur];
                if has_new != YES {
                    return None;
                }
                let mut display_time = CMTime {
                    value: 0,
                    timescale: 0,
                    flags: 0,
                    epoch: 0,
                };
                let pixbuf: *mut c_void = msg_send![
                    self.video_output,
                    copyPixelBufferForItemTime: cur
                    itemTimeForDisplay: &mut display_time as *mut CMTime
                ];
                if pixbuf.is_null() {
                    return None;
                }

                let lock_rc = CVPixelBufferLockBaseAddress(pixbuf, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);
                if lock_rc != 0 {
                    CVPixelBufferRelease(pixbuf);
                    return None;
                }

                let src_w = CVPixelBufferGetWidth(pixbuf);
                let src_h = CVPixelBufferGetHeight(pixbuf);
                let stride = CVPixelBufferGetBytesPerRow(pixbuf);
                let base = CVPixelBufferGetBaseAddress(pixbuf);

                let render_img = if !base.is_null() && src_w > 0 && src_h > 0 && stride >= src_w * 4
                {
                    // Decimate large (e.g. 4K) video frames on-the-fly to keep SpriteAtlas uploads fast.
                    let step = ((src_w.div_ceil(MAX_VIDEO_FRAME_WIDTH))
                        .max(src_h.div_ceil(MAX_VIDEO_FRAME_HEIGHT)))
                    .max(1);
                    let dst_w = (src_w / step).max(1);
                    let dst_h = (src_h / step).max(1);
                    let mut out = vec![0u8; dst_w * dst_h * 4];
                    let src_slice = std::slice::from_raw_parts(base, src_h * stride);
                    if step == 1 {
                        let row_bytes = dst_w * 4;
                        for y in 0..dst_h {
                            let s0 = y * stride;
                            let d0 = y * row_bytes;
                            out[d0..d0 + row_bytes].copy_from_slice(&src_slice[s0..s0 + row_bytes]);
                        }
                    } else {
                        for dy in 0..dst_h {
                            let sy = (dy * step).min(src_h - 1);
                            let s_row = sy * stride;
                            let d_row = dy * dst_w * 4;
                            for dx in 0..dst_w {
                                let sx = (dx * step).min(src_w - 1);
                                let sp = s_row + sx * 4;
                                let dp = d_row + dx * 4;
                                out[dp..dp + 4].copy_from_slice(&src_slice[sp..sp + 4]);
                            }
                        }
                    }
                    image::RgbaImage::from_raw(dst_w as u32, dst_h as u32, out)
                        .map(|buf| Arc::new(RenderImage::new(smallvec![image::Frame::new(buf)])))
                } else {
                    None
                };

                CVPixelBufferUnlockBaseAddress(pixbuf, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);
                CVPixelBufferRelease(pixbuf);
                render_img
            })
        }
    }

    impl Drop for NativeAvPlayer {
        fn drop(&mut self) {
            autoreleasepool(|| unsafe {
                if self.player != nil {
                    let _: () = msg_send![self.player, pause];
                    let _: () = msg_send![self.player, replaceCurrentItemWithPlayerItem: nil];
                    let _: () = msg_send![self.player, release];
                    self.player = nil;
                }
                if self.item != nil {
                    if self.video_output != nil {
                        let _: () = msg_send![self.item, removeOutput: self.video_output];
                    }
                    let _: () = msg_send![self.item, release];
                    self.item = nil;
                }
                if self.asset != nil {
                    let _: () = msg_send![self.asset, release];
                    self.asset = nil;
                }
                if self.video_output != nil {
                    let _: () = msg_send![self.video_output, release];
                    self.video_output = nil;
                }
            });
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod avf {
    use std::sync::Arc;
    use gpui::RenderImage;

    pub struct NativeAvPlayer;

    impl NativeAvPlayer {
        pub fn new(_url: &str, _is_video: bool, _muted: bool, _resume_at_ms: u64) -> Result<Self, String> {
            Err("Inline native media playback is unavailable on this platform".into())
        }
        pub fn play(&self) {}
        pub fn pause(&self) {}
        pub fn set_muted(&self, _muted: bool) {}
        pub fn seek_to_ms(&self, _ms: u64) {}
        pub fn poll_status(&self) -> (bool, Option<String>, u64, Option<u64>, bool) {
            (false, Some("Unavailable".into()), 0, None, false)
        }
        pub fn copy_current_frame(&self) -> Option<Arc<RenderImage>> {
            None
        }
    }
}

struct ActivePlayer {
    spec: MediaSpec,
    proxy_url: Option<String>,
    native: Option<avf::NativeAvPlayer>,
    status: MediaStatus,
    position_ms: u64,
    duration_ms: Option<u64>,
    muted: bool,
    interactive: bool,
    frame: Option<Arc<RenderImage>>,
    last_touched_at: Instant,
}

/// Main-thread media playback coordinator owned by `SuperappShell`.
#[derive(Default)]
pub struct MediaCoordinator {
    slots: HashMap<MediaKey, ActivePlayer>,
    saved_positions: HashMap<MediaKey, u64>,
    saved_durations: HashMap<MediaKey, u64>,
    failed_reasons: HashMap<MediaKey, String>,
    muted_overrides: HashMap<MediaKey, bool>,
    pending_validation: HashMap<MediaKey, (u64, MediaSpec, bool)>,
    next_validation_gen: u64,
    /// Tracks clips explicitly paused by the user so silent autoplay does not immediately restart
    /// them, while visibility/Overview/blur releases do NOT add to this set (so they auto-resume!).
    manually_paused: HashSet<MediaKey>,
    /// When `true` (used in headless unit tests), skips creating real `AVPlayer` objects while exercising full coordinator logic.
    #[cfg(any(test, feature = "test-harness"))]
    stub_native: bool,
}

impl MediaCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(any(test, feature = "test-harness"))]
    pub fn new_stubbed() -> Self {
        Self {
            stub_native: true,
            ..Self::default()
        }
    }

    #[cfg(any(test, feature = "test-harness"))]
    pub fn inject_frame_for_test(
        &mut self,
        panel_id: PanelId,
        media_id: &str,
        frame: Arc<RenderImage>,
    ) {
        let key = MediaKey::new(panel_id, media_id);
        self.slots.insert(
            key.clone(),
            ActivePlayer {
                spec: MediaSpec {
                    key,
                    kind: MediaKind::Video,
                    src_url: "https://example.com/test.mp4".into(),
                    muted: false,
                    looping: false,
                    autoplay: false,
                },
                proxy_url: None,
                native: None,
                status: MediaStatus::Paused,
                position_ms: 1000,
                duration_ms: Some(10_000),
                muted: false,
                interactive: true,
                frame: Some(frame),
                last_touched_at: Instant::now(),
            },
        );
    }

    pub fn is_muted(&self, key: &MediaKey, default_muted: bool) -> bool {
        self.slots
            .get(key)
            .map(|s| s.muted)
            .or_else(|| self.muted_overrides.get(key).copied())
            .unwrap_or(default_muted)
    }

    /// Returns a lightweight snapshot map for a specific panel (`media_id -> MediaViewSnapshot`).
    pub fn snapshots_for_panel(&self, panel_id: PanelId) -> HashMap<String, MediaViewSnapshot> {
        let mut out = HashMap::new();
        for (k, slot) in &self.slots {
            if k.panel_id == panel_id {
                out.insert(
                    k.media_id.clone(),
                    MediaViewSnapshot {
                        status: slot.status.clone(),
                        position_ms: slot.position_ms,
                        duration_ms: slot.duration_ms.or_else(|| self.saved_durations.get(k).copied()),
                        muted: slot.muted,
                        frame: slot.frame.clone(),
                    },
                );
            }
        }
        for (k, (_, spec, _)) in &self.pending_validation {
            if k.panel_id == panel_id {
                out.entry(k.media_id.clone()).or_insert_with(|| MediaViewSnapshot {
                    status: MediaStatus::Loading,
                    position_ms: self.saved_positions.get(k).copied().unwrap_or(0),
                    duration_ms: self.saved_durations.get(k).copied(),
                    muted: self.muted_overrides.get(k).copied().unwrap_or(spec.muted),
                    frame: None,
                });
            }
        }
        for (k, err) in &self.failed_reasons {
            if k.panel_id == panel_id {
                out.entry(k.media_id.clone()).or_insert_with(|| MediaViewSnapshot {
                    status: MediaStatus::Failed(err.clone()),
                    position_ms: self.saved_positions.get(k).copied().unwrap_or(0),
                    duration_ms: self.saved_durations.get(k).copied(),
                    muted: self.muted_overrides.get(k).copied().unwrap_or(false),
                    frame: None,
                });
            }
        }
        out
    }

    /// Returns `true` ONLY while any slot is actively `Loading` or `Playing` (0% idle CPU on pause!).
    pub fn needs_active_tick(&self) -> bool {
        self.slots
            .values()
            .any(|s| matches!(s.status, MediaStatus::Loading | MediaStatus::Playing))
    }

    /// Returns the most recently touched active `media_id` for `panel_id`, if any (used by `Y` shortcut).
    pub fn active_media_id_for_panel(&self, panel_id: PanelId) -> Option<String> {
        self.slots
            .iter()
            .filter(|(k, _)| k.panel_id == panel_id)
            .max_by_key(|(_, s)| s.last_touched_at)
            .map(|(k, _)| k.media_id.clone())
    }

    /// Toggles Play/Pause for `spec`. Pausing IMMEDIATELY releases the native decoder while
    /// preserving `resume_at_ms` & the last decoded frame. Returns `Some(spec)` when the caller
    /// must run async SSRF-guarded proxy setup off the UI thread before [`Self::finish_validation_and_play`],
    /// plus any dropped GPU `RenderImage`s to evict from GPUI's `SpriteAtlas`.
    pub fn request_toggle_play(
        &mut self,
        spec: MediaSpec,
        interactive: bool,
        now: Instant,
    ) -> (Option<(u64, MediaSpec)>, Vec<Arc<RenderImage>>) {
        let mut dropped = Vec::new();
        let key = spec.key.clone();
        self.failed_reasons.remove(&key);

        if self.pending_validation.remove(&key).is_some() {
            // User explicitly cancelled an in-flight load -> pause & mark manually paused.
            self.manually_paused.insert(key.clone());
            if let Some(slot) = self.slots.get_mut(&key) {
                Self::release_native_on_pause(&key, slot, &mut self.saved_positions, &mut self.saved_durations);
                slot.last_touched_at = now;
            }
            return (None, dropped);
        }

        if let Some(slot) = self.slots.get_mut(&key) {
            slot.last_touched_at = now;
            match slot.status {
                MediaStatus::Playing | MediaStatus::Loading => {
                    Self::release_native_on_pause(
                        &key,
                        slot,
                        &mut self.saved_positions,
                        &mut self.saved_durations,
                    );
                    self.manually_paused.insert(key);
                    return (None, dropped);
                }
                MediaStatus::Paused | MediaStatus::Ended | MediaStatus::Idle => {
                    let restart = matches!(slot.status, MediaStatus::Ended);
                    self.manually_paused.remove(&key);
                    if restart {
                        slot.position_ms = 0;
                        self.saved_positions.insert(key.clone(), 0);
                    }
                    // Native decoder was released on pause: transition to Loading (keeping last frame
                    // visible to avoid flicker) and prepare guarded proxy stream off the UI thread.
                    slot.status = MediaStatus::Loading;
                    slot.interactive = interactive;
                    slot.native = None;
                    let req_gen = self.alloc_validation_gen();
                    self.pending_validation.insert(key, (req_gen, spec.clone(), interactive));
                    return (Some((req_gen, spec)), dropped);
                }
                MediaStatus::Failed(_) => {
                    self.manually_paused.remove(&key);
                    if let Some(old) = self.slots.remove(&key)
                        && let Some(img) = old.frame
                    {
                        dropped.push(img);
                    }
                }
            }
        } else {
            self.manually_paused.remove(&key);
        }

        let req_gen = self.alloc_validation_gen();
        self.pending_validation.insert(key, (req_gen, spec.clone(), interactive));
        (Some((req_gen, spec)), dropped)
    }

    fn alloc_validation_gen(&mut self) -> u64 {
        self.next_validation_gen = self.next_validation_gen.wrapping_add(1).max(1);
        self.next_validation_gen
    }

    /// Returns `true` if a non-interactive silent autoplay clip can be admitted without evicting
    /// any interactive or actively `Playing`/`Loading` slot.
    fn can_admit_non_interactive(&self, key: &MediaKey) -> bool {
        if self.slots.contains_key(key) {
            return true;
        }
        let active_or_pending = self.slots.len() + self.pending_validation.len();
        if active_or_pending < MAX_ACTIVE_PLAYERS {
            return true;
        }
        self.slots.values().any(|s| {
            !s.interactive && !matches!(s.status, MediaStatus::Playing | MediaStatus::Loading)
        })
    }

    /// Starts or resumes a viewport-visible `autoplay && effective_muted` clip unless manually
    /// paused by the user, unmuted by the user, failed, already playing/loading, or blocked by
    /// 3 busy interactive/playing slots.
    pub fn maybe_request_autoplay(
        &mut self,
        spec: MediaSpec,
        visible_clips: &HashSet<MediaKey>,
        now: Instant,
    ) -> Option<(u64, MediaSpec)> {
        let effective_muted = self.is_muted(&spec.key, spec.muted);
        if !spec.autoplay || !effective_muted {
            return None;
        }
        if !visible_clips.contains(&spec.key)
            || self.manually_paused.contains(&spec.key)
            || self.pending_validation.contains_key(&spec.key)
            || self.failed_reasons.contains_key(&spec.key)
        {
            return None;
        }
        if let Some(slot) = self.slots.get(&spec.key)
            && matches!(slot.status, MediaStatus::Playing | MediaStatus::Loading)
        {
            return None;
        }
        if !self.can_admit_non_interactive(&spec.key) {
            return None;
        }
        if let Some(slot) = self.slots.get_mut(&spec.key) {
            slot.status = MediaStatus::Loading;
            slot.interactive = false;
            slot.last_touched_at = now;
        }
        let req_gen = self.alloc_validation_gen();
        self.pending_validation
            .insert(spec.key.clone(), (req_gen, spec.clone(), false));
        Some((req_gen, spec))
    }

    /// Completes async guarded-proxy preparation and starts playback ONLY if `req_gen` still matches
    /// the current pending request for `key` (preventing stale out-of-order completions from
    /// clobbering a newer play request!).
    pub fn finish_validation_and_play(
        &mut self,
        key: &MediaKey,
        req_gen: u64,
        validated_url: Result<String, String>,
        now: Instant,
    ) -> Vec<Arc<RenderImage>> {
        let mut dropped = Vec::new();
        if !self
            .pending_validation
            .get(key)
            .is_some_and(|(g, _, _)| *g == req_gen)
        {
            if let Ok(stale_proxy_url) = validated_url
                && let Ok(proxy) = superapp_rich_html::media_proxy::GuardedMediaProxy::global()
            {
                proxy.revoke_stream_url(&stale_proxy_url);
            }
            return dropped;
        }
        let Some((_, mut spec, req_interactive)) = self.pending_validation.remove(key) else {
            return dropped;
        };

        let url = match validated_url {
            Ok(u) => u,
            Err(err) => {
                if let Some(old) = self.slots.remove(key)
                    && let Some(img) = old.frame
                {
                    dropped.push(img);
                }
                self.failed_reasons.insert(key.clone(), err);
                return dropped;
            }
        };
        let proxy_url = url.starts_with("http://127.0.0.1:").then(|| url.clone());
        spec.src_url = url;

        // Derive effective interactive classification from the LIVE mute state so unmuting a
        // silent autoplay clip during proxy preparation ALWAYS enforces the interactive lock!
        let muted = self.muted_overrides.get(key).copied().unwrap_or(spec.muted);
        let interactive = req_interactive || !muted;

        if interactive {
            self.pause_other_interactive_players(key);
        }

        // Enforce strict 3-player LRU cap BEFORE instantiating a new native decoder!
        // Non-interactive autoplay NEVER evicts an interactive or actively Playing/Loading slot.
        let max_keep = if self.slots.contains_key(key) {
            MAX_ACTIVE_PLAYERS
        } else {
            MAX_ACTIVE_PLAYERS.saturating_sub(1)
        };
        let (admitted, evicted_frames) = self.evict_lru_to_capacity(max_keep, interactive, Some(key));
        dropped.extend(evicted_frames);
        if !admitted {
            if let Some(ref pu) = proxy_url
                && let Ok(proxy) = superapp_rich_html::media_proxy::GuardedMediaProxy::global()
            {
                proxy.revoke_stream_url(pu);
            }
            if let Some(slot) = self.slots.get_mut(key) {
                slot.status = MediaStatus::Paused;
            }
            return dropped;
        }

        let resume_at_ms = self.saved_positions.get(key).copied().unwrap_or(0);
        let saved_dur = self.saved_durations.get(key).copied();
        let is_video = spec.kind == MediaKind::Video;
        let existing_frame = self.slots.remove(key).and_then(|s| s.frame);

        #[cfg(any(test, feature = "test-harness"))]
        let native_res = if self.stub_native {
            Ok(None)
        } else {
            avf::NativeAvPlayer::new(&spec.src_url, is_video, muted, resume_at_ms).map(Some)
        };
        #[cfg(not(any(test, feature = "test-harness")))]
        let native_res =
            avf::NativeAvPlayer::new(&spec.src_url, is_video, muted, resume_at_ms).map(Some);

        match native_res {
            Ok(native) => {
                if let Some(ref p) = native {
                    p.play();
                }
                let status = if native.is_some() {
                    MediaStatus::Loading
                } else {
                    MediaStatus::Playing
                };
                self.slots.insert(
                    key.clone(),
                    ActivePlayer {
                        spec,
                        proxy_url,
                        native,
                        status,
                        position_ms: resume_at_ms,
                        duration_ms: saved_dur,
                        muted,
                        interactive,
                        frame: existing_frame,
                        last_touched_at: now,
                    },
                );
            }
            Err(err) => {
                if let Some(ref pu) = proxy_url
                    && let Ok(proxy) = superapp_rich_html::media_proxy::GuardedMediaProxy::global()
                {
                    proxy.revoke_stream_url(pu);
                }
                if let Some(img) = existing_frame {
                    dropped.push(img);
                }
                self.failed_reasons.insert(key.clone(), err);
            }
        }
        dropped
    }

    pub fn seek_fraction(&mut self, key: &MediaKey, fraction: f32, now: Instant) -> bool {
        let clamped = fraction.clamp(0.0, 1.0);
        let dur_opt = self
            .slots
            .get(key)
            .and_then(|s| s.duration_ms)
            .or_else(|| self.saved_durations.get(key).copied());
        if let Some(dur) = dur_opt
            && dur > 0
        {
            let target_ms = (dur as f64 * clamped as f64) as u64;
            self.saved_positions.insert(key.clone(), target_ms);
            if let Some(slot) = self.slots.get_mut(key) {
                slot.position_ms = target_ms;
                slot.last_touched_at = now;
                if matches!(slot.status, MediaStatus::Ended) {
                    slot.status = MediaStatus::Paused;
                }
                if let Some(ref native) = slot.native {
                    native.seek_to_ms(target_ms);
                }
            }
            return true;
        }
        false
    }

    pub fn toggle_mute(&mut self, key: &MediaKey, default_muted: bool) -> bool {
        let next = !self.is_muted(key, default_muted);
        self.muted_overrides.insert(key.clone(), next);
        if !next
            && let Some((_, _, pending_interactive)) = self.pending_validation.get_mut(key)
        {
            *pending_interactive = true;
        }
        let became_unmuted_playing = if let Some(slot) = self.slots.get_mut(key) {
            slot.muted = next;
            if let Some(ref native) = slot.native {
                native.set_muted(next);
            }
            if !next && matches!(slot.status, MediaStatus::Playing | MediaStatus::Loading) {
                slot.interactive = true;
                true
            } else {
                false
            }
        } else {
            false
        };
        if became_unmuted_playing {
            self.pause_other_interactive_players(key);
        }
        next
    }

    /// Polls active native players for status/position updates, new BGRA video frames, and
    /// end-of-stream looping / immediate release on End. Returns `(ui_changed, dropped_frames)`.
    pub fn poll_tick(&mut self, _now: Instant) -> (bool, Vec<Arc<RenderImage>>) {
        let mut changed = false;
        let mut dropped = Vec::new();
        let mut newly_failed: Vec<(MediaKey, String)> = Vec::new();

        for (key, slot) in &mut self.slots {
            let Some(ref native) = slot.native else {
                continue;
            };

            let (ready, err, pos_ms, dur_ms, rate_playing) = native.poll_status();
            if let Some(reason) = err {
                newly_failed.push((key.clone(), reason));
                changed = true;
                continue;
            }

            let prev_sec = slot.position_ms / 1000;
            let next_sec = pos_ms / 1000;
            if pos_ms != slot.position_ms {
                slot.position_ms = pos_ms;
                self.saved_positions.insert(key.clone(), pos_ms);
                if prev_sec != next_sec {
                    changed = true;
                }
            }
            if dur_ms != slot.duration_ms {
                slot.duration_ms = dur_ms;
                if let Some(d) = dur_ms {
                    self.saved_durations.insert(key.clone(), d);
                }
                changed = true;
            }

            if ready && matches!(slot.status, MediaStatus::Loading) {
                slot.status = if rate_playing {
                    MediaStatus::Playing
                } else {
                    MediaStatus::Paused
                };
                changed = true;
            }

            if let Some(new_frame) = native.copy_current_frame() {
                if let Some(old_frame) = slot.frame.replace(new_frame) {
                    dropped.push(old_frame);
                }
                changed = true;
            }

            // Detect end-of-stream and either loop seamlessly or immediately release decoder!
            if matches!(slot.status, MediaStatus::Playing)
                && let Some(dur) = slot.duration_ms
                && dur > 100
                && pos_ms + 80 >= dur
            {
                if slot.spec.looping {
                    native.seek_to_ms(0);
                    native.play();
                    slot.position_ms = 0;
                    changed = true;
                } else if !rate_playing {
                    slot.status = MediaStatus::Ended;
                    slot.native = None;
                    self.saved_positions.insert(key.clone(), 0);
                    changed = true;
                }
            }
        }

        for (key, reason) in newly_failed {
            if let Some(old) = self.slots.remove(&key)
                && let Some(img) = old.frame
            {
                dropped.push(img);
            }
            self.failed_reasons.insert(key, reason);
        }

        (changed, dropped)
    }

    /// Immediately pauses and releases ALL active native decoders (e.g. Overview zoom or window blur)
    /// while preserving `resume_at_ms` & last frames and NOT marking clips as manually paused.
    pub fn pause_all(&mut self) -> bool {
        let mut changed = !self.pending_validation.is_empty();
        self.pending_validation.clear();
        for (key, slot) in &mut self.slots {
            if matches!(slot.status, MediaStatus::Playing | MediaStatus::Loading)
                || slot.native.is_some()
            {
                Self::release_native_on_pause(
                    key,
                    slot,
                    &mut self.saved_positions,
                    &mut self.saved_durations,
                );
                changed = true;
            }
        }
        changed
    }

    /// Reconciles active decoders & pending loads against open panels, visible active-locus panels,
    /// and actual viewport-visible media clips (>=50% visible):
    /// - Closed panels: pruned completely (frames returned for deferred GPUI atlas eviction).
    /// - Overview/blur: pauses & releases ALL native decoders immediately.
    /// - Off-screen `<video>` (not in `visible_clips`) or off-locus panel: pauses & releases native
    ///   decoder immediately (preserving `resume_at_ms`, NOT setting `manually_paused`).
    /// - `<audio>` stays playing while its panel remains in `visible_panels` and `!overview_or_blurred`.
    pub fn reconcile_visibility(
        &mut self,
        open_panels: &HashSet<PanelId>,
        visible_panels: &HashSet<PanelId>,
        visible_clips: Option<&HashSet<MediaKey>>,
        overview_or_blurred: bool,
    ) -> Vec<Arc<RenderImage>> {
        let mut dropped = Vec::new();

        // 1. Prune completely closed panels (freeing all frames, decoders, and saved positions).
        let closed_keys: Vec<MediaKey> = self
            .slots
            .keys()
            .filter(|k| !open_panels.contains(&k.panel_id))
            .cloned()
            .collect();
        for k in closed_keys {
            if let Some(old) = self.slots.remove(&k)
                && let Some(img) = old.frame
            {
                dropped.push(img);
            }
        }
        self.saved_positions
            .retain(|k, _| open_panels.contains(&k.panel_id));
        self.saved_durations
            .retain(|k, _| open_panels.contains(&k.panel_id));
        self.failed_reasons
            .retain(|k, _| open_panels.contains(&k.panel_id));
        self.muted_overrides
            .retain(|k, _| open_panels.contains(&k.panel_id));
        self.pending_validation
            .retain(|k, _| open_panels.contains(&k.panel_id));
        self.manually_paused
            .retain(|k| open_panels.contains(&k.panel_id));

        if overview_or_blurred {
            self.pause_all();
            return dropped;
        }

        // 2. Cancel pending validations for clips no longer visible.
        self.pending_validation.retain(|k, (_, spec, _)| {
            if !visible_panels.contains(&k.panel_id) {
                return false;
            }
            if let Some(clips) = visible_clips
                && spec.kind == MediaKind::Video
                && !clips.contains(k)
            {
                return false;
            }
            true
        });

        // 3. Release native decoders immediately for off-locus panels or off-screen `<video>` clips.
        for (key, slot) in &mut self.slots {
            let keep_alive = if !visible_panels.contains(&key.panel_id) {
                false
            } else if slot.spec.kind == MediaKind::Video {
                visible_clips.is_none_or(|clips| clips.contains(key))
            } else {
                true // Audio keeps playing while its panel stays open in active locus!
            };
            if !keep_alive
                && (matches!(slot.status, MediaStatus::Playing | MediaStatus::Loading)
                    || slot.native.is_some())
            {
                Self::release_native_on_pause(
                    key,
                    slot,
                    &mut self.saved_positions,
                    &mut self.saved_durations,
                );
            }
        }

        dropped
    }

    /// Releases all players & frames cleanly on app shutdown.
    pub fn release_all(&mut self) -> Vec<Arc<RenderImage>> {
        let mut dropped = Vec::new();
        self.pending_validation.clear();
        for (_, slot) in self.slots.drain() {
            if let Some(pu) = slot.proxy_url
                && let Ok(proxy) = superapp_rich_html::media_proxy::GuardedMediaProxy::global()
            {
                proxy.revoke_stream_url(&pu);
            }
            if let Some(img) = slot.frame {
                dropped.push(img);
            }
        }
        dropped
    }

    fn release_native_on_pause(
        key: &MediaKey,
        slot: &mut ActivePlayer,
        saved_positions: &mut HashMap<MediaKey, u64>,
        saved_durations: &mut HashMap<MediaKey, u64>,
    ) {
        if let Some(pu) = slot.proxy_url.take()
            && let Ok(proxy) = superapp_rich_html::media_proxy::GuardedMediaProxy::global()
        {
            proxy.revoke_stream_url(&pu);
        }
        if let Some(native) = slot.native.take() {
            native.pause();
            drop(native);
        }
        saved_positions.insert(key.clone(), slot.position_ms);
        if let Some(d) = slot.duration_ms {
            saved_durations.insert(key.clone(), d);
        }
        if matches!(slot.status, MediaStatus::Playing | MediaStatus::Loading) {
            slot.status = MediaStatus::Paused;
        }
    }

    /// Enforces the one-at-a-time interactive lock: pauses & releases ONLY competing `interactive`
    /// slots and pending interactive validations — NEVER pauses silent autoplay loops!
    fn pause_other_interactive_players(&mut self, keep: &MediaKey) {
        for (key, slot) in &mut self.slots {
            if key != keep
                && slot.interactive
                && (matches!(slot.status, MediaStatus::Playing | MediaStatus::Loading)
                    || slot.native.is_some())
            {
                Self::release_native_on_pause(
                    key,
                    slot,
                    &mut self.saved_positions,
                    &mut self.saved_durations,
                );
            }
        }
        self.pending_validation
            .retain(|k, (_, _, is_interactive)| k == keep || !*is_interactive);
    }

    /// Evicts slots until `self.slots.len() <= max_keep`.
    /// When `requester_interactive == false` (silent autoplay), NEVER evicts any interactive or
    /// actively `Playing`/`Loading` slot; returns `false` if capacity cannot be freed safely.
    fn evict_lru_to_capacity(
        &mut self,
        max_keep: usize,
        requester_interactive: bool,
        protected: Option<&MediaKey>,
    ) -> (bool, Vec<Arc<RenderImage>>) {
        let mut dropped = Vec::new();
        while self.slots.len() > max_keep {
            let victim = if requester_interactive {
                self.slots
                    .iter()
                    .filter(|(k, _)| protected != Some(*k))
                    .min_by_key(|(_, s)| {
                        let playing_prio = u8::from(matches!(
                            s.status,
                            MediaStatus::Playing | MediaStatus::Loading
                        ));
                        let inter_prio = u8::from(s.interactive);
                        (playing_prio, inter_prio, s.last_touched_at)
                    })
                    .map(|(k, _)| k.clone())
            } else {
                // Silent autoplay may ONLY evict non-interactive, non-playing slots!
                self.slots
                    .iter()
                    .filter(|(k, s)| {
                        protected != Some(*k)
                            && !s.interactive
                            && !matches!(s.status, MediaStatus::Playing | MediaStatus::Loading)
                    })
                    .min_by_key(|(_, s)| s.last_touched_at)
                    .map(|(k, _)| k.clone())
            };
            let Some(k) = victim else {
                return (false, dropped);
            };
            if let Some(old) = self.slots.remove(&k) {
                self.saved_positions.insert(k.clone(), old.position_ms);
                if let Some(d) = old.duration_ms {
                    self.saved_durations.insert(k, d);
                }
                if let Some(img) = old.frame {
                    dropped.push(img);
                }
            }
        }
        (true, dropped)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn spec(panel: u64, id: &str, url: &str) -> MediaSpec {
        MediaSpec {
            key: MediaKey::new(PanelId(panel), id),
            kind: MediaKind::Video,
            src_url: url.into(),
            muted: false,
            looping: false,
            autoplay: false,
        }
    }

    fn silent_loop_spec(panel: u64, id: &str, url: &str) -> MediaSpec {
        MediaSpec {
            key: MediaKey::new(PanelId(panel), id),
            kind: MediaKind::Video,
            src_url: url.into(),
            muted: true,
            looping: true,
            autoplay: true,
        }
    }

    #[test]
    fn coordinator_enforces_lru_cap_3_single_interactive_lock_and_resume_position() {
        let mut coord = MediaCoordinator::new_stubbed();
        let t0 = Instant::now();

        for i in 0..4u64 {
            let s = spec(1, &format!("clip-{i}"), &format!("https://example.com/{i}.mp4"));
            let (req, _) = coord.request_toggle_play(s.clone(), true, t0 + Duration::from_secs(i));
            let (req_gen, _) = req.unwrap();
            coord.finish_validation_and_play(
                &s.key,
                req_gen,
                Ok(s.src_url.clone()),
                t0 + Duration::from_secs(i),
            );
            // Simulate playback progress on clip-0 before it gets evicted at i == 3.
            if i == 0 {
                coord.slots.get_mut(&s.key).unwrap().position_ms = 12_500;
            }
        }

        // Strict cap of 3 active players: clip-0 must have been evicted with resume_at_ms preserved!
        assert_eq!(coord.slots.len(), 3);
        let k0 = MediaKey::new(PanelId(1), "clip-0");
        assert!(!coord.slots.contains_key(&k0));
        assert_eq!(coord.saved_positions.get(&k0), Some(&12_500));

        // Strict one-at-a-time interactive playback: ONLY clip-3 is Playing; clip-1 and clip-2 Paused!
        let playing: Vec<String> = coord
            .slots
            .iter()
            .filter(|(_, s)| matches!(s.status, MediaStatus::Playing))
            .map(|(k, _)| k.media_id.clone())
            .collect();
        assert_eq!(playing, vec!["clip-3"]);

        // Resuming evicted clip-0 starts cleanly at preserved 12_500ms!
        let s0 = spec(1, "clip-0", "https://example.com/0.mp4");
        let (req, _) = coord.request_toggle_play(s0.clone(), true, t0 + Duration::from_secs(10));
        let (gen0, _) = req.unwrap();
        coord.finish_validation_and_play(&s0.key, gen0, Ok(s0.src_url), t0 + Duration::from_secs(10));
        assert_eq!(coord.slots.get(&k0).unwrap().position_ms, 12_500);
        assert_eq!(coord.slots.len(), 3);
    }

    #[test]
    fn pause_immediately_releases_native_decoder_and_stops_active_tick() {
        let mut coord = MediaCoordinator::new_stubbed();
        let t0 = Instant::now();
        let s = spec(1, "v1", "https://example.com/v1.mp4");
        let (req_gen, _) = coord.request_toggle_play(s.clone(), true, t0).0.unwrap();
        coord.finish_validation_and_play(&s.key, req_gen, Ok(s.src_url.clone()), t0);
        coord.slots.get_mut(&s.key).unwrap().position_ms = 8_200;
        assert!(coord.needs_active_tick());

        // Pausing must IMMEDIATELY stop active ticks, release native handle, and preserve position!
        let (req, _) = coord.request_toggle_play(s.clone(), true, t0 + Duration::from_secs(1));
        assert!(req.is_none());
        let slot = coord.slots.get(&s.key).unwrap();
        assert_eq!(slot.status, MediaStatus::Paused);
        assert!(slot.native.is_none());
        assert!(!coord.needs_active_tick(), "0% idle CPU immediately upon pause");
        assert_eq!(coord.saved_positions.get(&s.key), Some(&8_200));
        assert!(coord.manually_paused.contains(&s.key));
    }

    #[test]
    fn interactive_playback_lock_preserves_silent_autoplay_loops() {
        let mut coord = MediaCoordinator::new_stubbed();
        let t0 = Instant::now();
        let loop_clip = silent_loop_spec(1, "gif-loop", "https://example.com/loop.mp4");
        let vis: HashSet<MediaKey> = [loop_clip.key.clone()].into_iter().collect();

        // Start silent autoplay loop.
        let (gen_l, _) = coord.maybe_request_autoplay(loop_clip.clone(), &vis, t0).unwrap();
        coord.finish_validation_and_play(&loop_clip.key, gen_l, Ok(loop_clip.src_url.clone()), t0);
        assert_eq!(coord.slots.get(&loop_clip.key).unwrap().status, MediaStatus::Playing);

        // Start interactive unmuted audio -> MUST NOT pause the silent autoplay loop!
        let mut audio = spec(1, "podcast", "https://example.com/pod.mp3");
        audio.kind = MediaKind::Audio;
        let (gen_a, _) = coord
            .request_toggle_play(audio.clone(), true, t0 + Duration::from_secs(1))
            .0
            .unwrap();
        coord.finish_validation_and_play(
            &audio.key,
            gen_a,
            Ok(audio.src_url.clone()),
            t0 + Duration::from_secs(1),
        );

        assert_eq!(coord.slots.get(&audio.key).unwrap().status, MediaStatus::Playing);
        assert_eq!(
            coord.slots.get(&loop_clip.key).unwrap().status,
            MediaStatus::Playing,
            "interactive audio must NOT pause unrelated silent autoplay loop"
        );
    }

    #[test]
    fn non_interactive_autoplay_never_evicts_interactive_or_playing_slots() {
        let mut coord = MediaCoordinator::new_stubbed();
        let t0 = Instant::now();
        // Fill all 3 slots with interactive clips (1 playing, 2 paused).
        for i in 0..3u64 {
            let s = spec(1, &format!("inter-{i}"), &format!("https://example.com/{i}.mp4"));
            let (req_gen, _) = coord
                .request_toggle_play(s.clone(), true, t0 + Duration::from_secs(i))
                .0
                .unwrap();
            coord.finish_validation_and_play(&s.key, req_gen, Ok(s.src_url), t0 + Duration::from_secs(i));
        }
        assert_eq!(coord.slots.len(), 3);

        // A 4th silent autoplay clip enters viewport -> MUST be skipped, NEVER evicting interactive slots!
        let auto = silent_loop_spec(1, "auto-4", "https://example.com/auto.mp4");
        let vis: HashSet<MediaKey> = [auto.key.clone()].into_iter().collect();
        assert!(
            coord.maybe_request_autoplay(auto.clone(), &vis, t0 + Duration::from_secs(5)).is_none(),
            "silent autoplay must not request start when all 3 slots are interactive"
        );
        // Even if finish_validation_and_play is reached, eviction refuses to drop interactive slots!
        let g = coord.alloc_validation_gen();
        coord
            .pending_validation
            .insert(auto.key.clone(), (g, auto.clone(), false));
        coord.finish_validation_and_play(&auto.key, g, Ok(auto.src_url), t0 + Duration::from_secs(5));
        assert!(!coord.slots.contains_key(&auto.key));
        assert_eq!(coord.slots.len(), 3);
        assert!(coord.slots.contains_key(&MediaKey::new(PanelId(1), "inter-0")));
        assert!(coord.slots.contains_key(&MediaKey::new(PanelId(1), "inter-2")));
    }

    #[test]
    fn viewport_visibility_pauses_offscreen_video_and_auto_resumes_unless_manually_paused() {
        let mut coord = MediaCoordinator::new_stubbed();
        let t0 = Instant::now();
        let clip = silent_loop_spec(1, "loop-1", "https://example.com/l1.mp4");
        let open: HashSet<PanelId> = [PanelId(1)].into_iter().collect();

        // Below the fold -> must NOT start!
        let empty_vis = HashSet::new();
        assert!(coord.maybe_request_autoplay(clip.clone(), &empty_vis, t0).is_none());

        // Scrolls into viewport -> starts!
        let vis: HashSet<MediaKey> = [clip.key.clone()].into_iter().collect();
        let (g1, _) = coord.maybe_request_autoplay(clip.clone(), &vis, t0).unwrap();
        coord.finish_validation_and_play(&clip.key, g1, Ok(clip.src_url.clone()), t0);
        assert_eq!(coord.slots.get(&clip.key).unwrap().status, MediaStatus::Playing);

        // Scrolls back off-screen -> immediately paused, NOT marked manually_paused!
        coord.reconcile_visibility(&open, &open, Some(&empty_vis), false);
        assert_eq!(coord.slots.get(&clip.key).unwrap().status, MediaStatus::Paused);
        assert!(!coord.manually_paused.contains(&clip.key));

        // Scrolls back into view -> automatically resumes!
        let (g2, _) = coord
            .maybe_request_autoplay(clip.clone(), &vis, t0 + Duration::from_secs(2))
            .unwrap();
        coord.finish_validation_and_play(
            &clip.key,
            g2,
            Ok(clip.src_url.clone()),
            t0 + Duration::from_secs(2),
        );
        assert_eq!(coord.slots.get(&clip.key).unwrap().status, MediaStatus::Playing);

        // User explicitly clicks Pause -> marked manually_paused -> stays paused while visible!
        coord.request_toggle_play(clip.clone(), false, t0 + Duration::from_secs(3));
        assert_eq!(coord.slots.get(&clip.key).unwrap().status, MediaStatus::Paused);
        assert!(coord.manually_paused.contains(&clip.key));
        assert!(coord.maybe_request_autoplay(clip.clone(), &vis, t0 + Duration::from_secs(4)).is_none());
    }

    #[test]
    fn unmuted_autoplay_clip_does_not_auto_resume_after_visibility_or_overview_release() {
        let mut coord = MediaCoordinator::new_stubbed();
        let t0 = Instant::now();
        let clip = silent_loop_spec(1, "loop-unmuted", "https://example.com/u.mp4");
        let vis: HashSet<MediaKey> = [clip.key.clone()].into_iter().collect();
        let open: HashSet<PanelId> = [PanelId(1)].into_iter().collect();

        // Start silent autoplay loop, then user explicitly unmutes it!
        let (g1, _) = coord.maybe_request_autoplay(clip.clone(), &vis, t0).unwrap();
        coord.finish_validation_and_play(&clip.key, g1, Ok(clip.src_url.clone()), t0);
        let next_muted = coord.toggle_mute(&clip.key, clip.muted);
        assert!(!next_muted, "clip should now be unmuted");
        assert!(coord.slots.get(&clip.key).unwrap().interactive);

        // Overview / visibility exit pauses it, then competing audible podcast starts.
        coord.reconcile_visibility(&open, &open, Some(&HashSet::new()), false);
        assert_eq!(coord.slots.get(&clip.key).unwrap().status, MediaStatus::Paused);

        // Scrolling back into view MUST NOT auto-resume the explicitly unmuted clip audibly!
        assert!(
            coord
                .maybe_request_autoplay(clip.clone(), &vis, t0 + Duration::from_secs(2))
                .is_none(),
            "explicitly unmuted clip must require manual Play and never auto-resume audibly"
        );
    }

    #[test]
    fn out_of_order_proxy_preparation_completions_respect_generation_guard() {
        let mut coord = MediaCoordinator::new_stubbed();
        let t0 = Instant::now();
        let s = spec(1, "gen-clip", "https://example.com/gen.mp4");

        // Request A (gen_a) starts, gets cancelled, then Request B (gen_b) starts!
        let (gen_a, _) = coord.request_toggle_play(s.clone(), true, t0).0.unwrap();
        coord.request_toggle_play(s.clone(), true, t0 + Duration::from_millis(10)); // cancel A
        let (gen_b, _) = coord
            .request_toggle_play(s.clone(), true, t0 + Duration::from_millis(20))
            .0
            .unwrap();
        assert_ne!(gen_a, gen_b);

        // Stale Request A fails late -> MUST be ignored and MUST NOT remove/fail Request B!
        coord.finish_validation_and_play(
            &s.key,
            gen_a,
            Err("stale network failure".into()),
            t0 + Duration::from_millis(30),
        );
        assert!(coord.pending_validation.contains_key(&s.key));
        assert!(!coord.failed_reasons.contains_key(&s.key));

        // Fresh Request B succeeds -> plays cleanly!
        coord.finish_validation_and_play(
            &s.key,
            gen_b,
            Ok(s.src_url.clone()),
            t0 + Duration::from_millis(40),
        );
        assert_eq!(coord.slots.get(&s.key).unwrap().status, MediaStatus::Playing);
    }

    #[cfg(all(target_os = "macos", feature = "test-harness"))]
    #[test]
    fn avurlasset_forbids_all_external_quicktime_references_to_blocked_endpoints() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Canary TCP listener representing a blocked private/loopback target!
        let canary = TcpListener::bind("127.0.0.1:0").unwrap();
        let canary_port = canary.local_addr().unwrap().port();
        let canary_hits = Arc::new(AtomicUsize::new(0));
        let canary_hits_srv = Arc::clone(&canary_hits);
        canary.set_nonblocking(true).unwrap();
        let canary_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let canary_stop_srv = Arc::clone(&canary_stop);
        let canary_thread = std::thread::spawn(move || {
            while !canary_stop_srv.load(Ordering::Relaxed) {
                if let Ok((mut s, _)) = canary.accept() {
                    canary_hits_srv.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });

        // Build a valid minimal QuickTime reference movie (`moov -> rmra -> rmda -> rdrf`)
        // pointing via `url ` data ref at the canary loopback endpoint!
        fn qt_atom(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            out.extend_from_slice(fourcc);
            out.extend_from_slice(payload);
            out
        }
        let target_url = format!("http://127.0.0.1:{canary_port}/secret.mp4\0");
        let mut rdrf_payload = Vec::new();
        rdrf_payload.extend_from_slice(&0u32.to_be_bytes()); // version + flags (0 = external)
        rdrf_payload.extend_from_slice(b"url ");
        rdrf_payload.extend_from_slice(&(target_url.len() as u32).to_be_bytes());
        rdrf_payload.extend_from_slice(target_url.as_bytes());
        let mov_bytes = qt_atom(
            b"moov",
            &qt_atom(b"rmra", &qt_atom(b"rmda", &qt_atom(b"rdrf", &rdrf_payload))),
        );

        // Serve the QuickTime reference movie on a local HTTP server through GuardedMediaProxy.
        let srv = TcpListener::bind("127.0.0.1:0").unwrap();
        let srv_port = srv.local_addr().unwrap().port();
        let mov_srv = mov_bytes.clone();
        let _srv_thread = std::thread::spawn(move || {
            for _ in 0..8 {
                let Ok((mut s, _)) = srv.accept() else {
                    break;
                };
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.contains("bytes=0-0") {
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/quicktime\r\nContent-Range: bytes 0-0/{}\r\nContent-Length: 1\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        mov_srv.len()
                    );
                    let _ = s.write_all(hdr.as_bytes());
                    let _ = s.write_all(&mov_srv[..1]);
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/quicktime\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        mov_srv.len()
                    );
                    let _ = s.write_all(hdr.as_bytes());
                    let _ = s.write_all(&mov_srv);
                }
            }
        });

        let mut overrides = superapp_rich_html::images::MediaHostOverrides::default();
        overrides.map.insert(
            ("http".into(), "qt-ref.example".into(), 80),
            std::net::SocketAddr::from(([127, 0, 0, 1], srv_port)),
        );
        let proxy = superapp_rich_html::media_proxy::GuardedMediaProxy::start_for_test(Some(
            overrides,
        ))
        .unwrap();
        let proxy_url = proxy
            .prepare_stream_url_blocking("http://qt-ref.example/ref.mov")
            .unwrap();

        let player = avf::NativeAvPlayer::new(&proxy_url, true, true, 0).unwrap();
        assert_eq!(
            player.reference_restrictions(),
            0xFFFF,
            "AVURLAsset must enforce AVAssetReferenceRestrictionForbidAll (0xFFFF)"
        );
        player.play();
        for _ in 0..20 {
            let _ = player.poll_status();
            std::thread::sleep(Duration::from_millis(15));
        }
        drop(player);
        canary_stop.store(true, Ordering::Relaxed);
        let _ = canary_thread.join();
        assert_eq!(
            canary_hits.load(Ordering::SeqCst),
            0,
            "AVFoundation must NEVER contact external URL references inside QuickTime containers!"
        );
    }

    #[test]
    fn unmuting_pending_silent_autoplay_enforces_interactive_playback_lock() {
        let mut coord = MediaCoordinator::new_stubbed();
        let now = Instant::now();
        let p = PanelId(42);

        // 1. Audio A is actively playing interactively.
        let audio_a = MediaSpec {
            key: MediaKey::new(p, "audio-a"),
            kind: MediaKind::Audio,
            src_url: "https://example.com/a.mp3".into(),
            muted: false,
            looping: false,
            autoplay: false,
        };
        let (pend_a, _) = coord.request_toggle_play(audio_a.clone(), true, now);
        let (gen_a, _) = pend_a.unwrap();
        coord.finish_validation_and_play(&audio_a.key, gen_a, Ok(audio_a.src_url.clone()), now);
        assert_eq!(coord.slots[&audio_a.key].status, MediaStatus::Playing);

        // 2. Silent autoplay B starts preparing its proxy (exists only in pending_validation, interactive=false).
        let video_b = MediaSpec {
            key: MediaKey::new(p, "video-b"),
            kind: MediaKind::Video,
            src_url: "https://example.com/b.mp4".into(),
            muted: true,
            looping: true,
            autoplay: true,
        };
        let visible: HashSet<MediaKey> = [video_b.key.clone()].into_iter().collect();
        let (gen_b, _) = coord
            .maybe_request_autoplay(video_b.clone(), &visible, now)
            .expect("silent autoplay must be admitted");

        // 3. User unmutes B BEFORE its proxy preparation completes.
        let muted_now = coord.toggle_mute(&video_b.key, video_b.muted);
        assert!(!muted_now, "B must now be unmuted");

        // 4. B's proxy preparation finishes -> MUST classify B as interactive and PAUSE audio A!
        coord.finish_validation_and_play(&video_b.key, gen_b, Ok(video_b.src_url.clone()), now);
        assert_eq!(coord.slots[&video_b.key].status, MediaStatus::Playing);
        assert!(!coord.slots[&video_b.key].muted);
        assert!(coord.slots[&video_b.key].interactive);
        assert_eq!(
            coord.slots[&audio_a.key].status,
            MediaStatus::Paused,
            "unmuting pending silent autoplay B must pause actively playing interactive audio A"
        );
    }

    #[test]
    fn ssrf_media_proxy_rejects_loopback_private_file_and_hls_urls() {
        assert!(prepare_guarded_media_url("http://127.0.0.1/clip.mp4").is_err());
        assert!(prepare_guarded_media_url("http://localhost/clip.mp4").is_err());
        assert!(prepare_guarded_media_url("http://169.254.169.254/latest").is_err());
        assert!(prepare_guarded_media_url("file:///etc/passwd").is_err());
        assert!(prepare_guarded_media_url("javascript:alert(1)").is_err());
        assert!(prepare_guarded_media_url("https://example.com/live/stream.m3u8").is_err());
        assert!(prepare_guarded_media_url("https://example.com/live/manifest.mpd").is_err());
    }
}
