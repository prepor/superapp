//! Native macOS media playback for `Brick::FileViewer(Media)`:
//! - Video & standard audio (`.mp4`, `.m4v`, `.mov`, `.mp3`, `.m4a`, `.aac`, `.wav`, `.flac`):
//!   `AVPlayer` + `AVPlayerItemVideoOutput` (`kCVPixelFormatType_32BGRA`) delivering hardware-decoded
//!   frames directly into GPUI `Arc<RenderImage>` so clipping, rounded corners, and 120 FPS
//!   `ScaledSubtree` Overview zoom work with ZERO floating `NSView` overlays.
//! - Ogg/Opus voice notes & audio (`.ogg`, `.oga`, `.opus`): software decoded via
//!   `superapp_files::opus` and played through CoreAudio `AudioQueue` with exact seek & position.

use std::path::Path;
use std::sync::Arc;

use gpui::RenderImage;

/// Live playback telemetry polled while a media clip is active.
#[derive(Clone, Debug, Default)]
pub struct MediaPlaybackSnapshot {
    pub playing: bool,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub aspect_ratio: Option<(u32, u32)>,
    pub error: Option<String>,
}

/// Active native playback handle (strictly one-at-a-time in `SuperappShell`).
pub struct MacMediaSession {
    pub panel_id: u64,
    pub media_id: u64,
    pub local_path: String,
    #[cfg(target_os = "macos")]
    inner: MacMediaInner,
}

#[cfg(target_os = "macos")]
enum MacMediaInner {
    Av(av_impl::AvPlayerSession),
    Opus(opus_audio::OpusQueuePlayer),
}

impl MacMediaSession {
    pub fn open(
        panel_id: u64,
        media_id: u64,
        local_path: &str,
        is_video: bool,
    ) -> Result<Self, String> {
        let path = Path::new(local_path);
        #[cfg(target_os = "macos")]
        {
            if !is_video && superapp_files::opus::decode::is_opus_extension(path) {
                let player = opus_audio::OpusQueuePlayer::open(path)?;
                return Ok(Self {
                    panel_id,
                    media_id,
                    local_path: local_path.to_string(),
                    inner: MacMediaInner::Opus(player),
                });
            }
            let player = av_impl::AvPlayerSession::open(path, is_video)?;
            Ok(Self {
                panel_id,
                media_id,
                local_path: local_path.to_string(),
                inner: MacMediaInner::Av(player),
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (panel_id, media_id, path, is_video);
            Err("Native macOS media player is only available on macOS".into())
        }
    }

    #[cfg(target_os = "macos")]
    pub fn open_from_decoded_opus(
        panel_id: u64,
        media_id: u64,
        local_path: &str,
        decoded: superapp_files::opus::decode::DecodedOpus,
    ) -> Result<Self, String> {
        let player = opus_audio::OpusQueuePlayer::from_decoded(decoded)?;
        Ok(Self {
            panel_id,
            media_id,
            local_path: local_path.to_string(),
            inner: MacMediaInner::Opus(player),
        })
    }

    pub fn set_playing(&mut self, playing: bool) {
        #[cfg(target_os = "macos")]
        match &mut self.inner {
            MacMediaInner::Av(p) => p.set_playing(playing),
            MacMediaInner::Opus(p) => p.set_playing(playing),
        }
        #[cfg(not(target_os = "macos"))]
        let _ = playing;
    }

    pub fn seek_ms(&mut self, ms: u64) {
        self.seek_ms_exact(ms, true);
    }

    pub fn seek_ms_exact(&mut self, ms: u64, exact: bool) {
        #[cfg(target_os = "macos")]
        match &mut self.inner {
            MacMediaInner::Av(p) => p.seek_ms_exact(ms, exact),
            MacMediaInner::Opus(p) => p.seek_ms(ms),
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (ms, exact);
    }

    /// Returns a newly decoded BGRA `RenderImage` when a new video frame is ready.
    pub fn poll_video_frame(&mut self) -> Option<Arc<RenderImage>> {
        #[cfg(target_os = "macos")]
        match &mut self.inner {
            MacMediaInner::Av(p) => p.poll_video_frame(),
            MacMediaInner::Opus(_) => None,
        }
        #[cfg(not(target_os = "macos"))]
        None
    }

    pub fn snapshot(&mut self) -> MediaPlaybackSnapshot {
        #[cfg(target_os = "macos")]
        match &mut self.inner {
            MacMediaInner::Av(p) => p.snapshot(),
            MacMediaInner::Opus(p) => p.snapshot(),
        }
        #[cfg(not(target_os = "macos"))]
        MediaPlaybackSnapshot::default()
    }
}

/// Returns `true` on macOS when `path` is an evicted/cloud-only dataless FileProvider / iCloud
/// placeholder (`SF_DATALESS` set on `stat.st_flags`) that must be materialized before playback.
#[cfg(target_os = "macos")]
pub fn is_macos_dataless_file(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    const SF_DATALESS: u32 = 0x4000_0000;
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::stat(c_path.as_ptr(), &mut st) } != 0 {
        return false;
    }
    (st.st_flags & SF_DATALESS) != 0
}

#[cfg(not(target_os = "macos"))]
pub fn is_macos_dataless_file(_path: &Path) -> bool {
    false
}

/// Triggers iCloud / FileProvider download + materialization for a cloud-backed media file
/// on a dedicated single-flight worker thread, polling `cancel` during asynchronous cloud
/// download before falling back to a blocking open/read if a third-party FileProvider needs it.
#[cfg(target_os = "macos")]
pub fn materialize_cloud_file_cancellable(
    path: &Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(), String> {
    use std::io::Read;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    av_impl::trigger_cloud_download(path);

    // Give iCloud Drive / CloudDocs async download a cancellable window first so cancelling
    // a large video never hangs waiting on a synchronous blocking read().
    let deadline = Instant::now() + Duration::from_secs(3);
    while is_macos_dataless_file(path) && Instant::now() < deadline {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    if !is_macos_dataless_file(path) {
        return Ok(());
    }

    // Fallback for third-party macOS FileProviders (e.g. Google Drive / Dropbox) that only
    // start materialization on POSIX open/read; still runs strictly single-flight off GPUI's pool.
    let mut f = std::fs::File::open(path)
        .map_err(|e| format!("Could not download cloud media {}: {e}", path.display()))?;
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let mut buf = [0u8; 4096];
    let _ = f
        .read(&mut buf)
        .map_err(|e| format!("Could not materialize cloud media {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn materialize_cloud_file_cancellable(
    _path: &Path,
    _cancel: &std::sync::atomic::AtomicBool,
) -> Result<(), String> {
    Ok(())
}

// ---------------------------------------------------------------------------
// macOS AVPlayer + AVPlayerItemVideoOutput -> GPUI RenderImage
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
mod av_impl {
    use super::*;
    use std::ffi::{CStr, CString, c_void};

    use std::time::{Duration, Instant};

    use objc::rc::autoreleasepool;
    use objc::runtime::{BOOL, NO, Object, YES};
    use objc::{class, msg_send, sel, sel_impl};
    use smallvec::SmallVec;

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    struct CMTime {
        value: i64,
        timescale: i32,
        flags: u32,
        epoch: i64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    const K_CM_TIME_FLAGS_VALID: u32 = 1;
    const K_CV_PIXEL_FORMAT_TYPE_32_BGRA: u32 = 0x4247_5241;
    const K_CV_PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 1;

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "CoreMedia", kind = "framework")]
    unsafe extern "C" {
        fn CMTimeMake(value: i64, timescale: i32) -> CMTime;
        fn CMTimeGetSeconds(time: CMTime) -> f64;
    }

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        static kCVPixelBufferPixelFormatTypeKey: *const Object;
        fn CVPixelBufferLockBaseAddress(buf: *mut c_void, flags: u64) -> i32;
        fn CVPixelBufferUnlockBaseAddress(buf: *mut c_void, flags: u64) -> i32;
        fn CVPixelBufferGetBaseAddress(buf: *mut c_void) -> *const u8;
        fn CVPixelBufferGetWidth(buf: *mut c_void) -> usize;
        fn CVPixelBufferGetHeight(buf: *mut c_void) -> usize;
        fn CVPixelBufferGetBytesPerRow(buf: *mut c_void) -> usize;
        fn CVPixelBufferRelease(buf: *mut c_void);
    }

    pub fn trigger_cloud_download(path: &Path) {
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let Ok(c_path) = CString::new(resolved.to_string_lossy().as_bytes()) else {
            return;
        };
        autoreleasepool(|| unsafe {
            let ns_path: *mut Object =
                msg_send![class!(NSString), stringWithUTF8String: c_path.as_ptr()];
            if ns_path.is_null() {
                return;
            }
            let url: *mut Object =
                msg_send![class!(NSURL), fileURLWithPath: ns_path isDirectory: NO];
            if url.is_null() {
                return;
            }
            let fm: *mut Object = msg_send![class!(NSFileManager), defaultManager];
            if !fm.is_null() {
                let mut err: *mut Object = std::ptr::null_mut();
                let _: BOOL = msg_send![fm, startDownloadingUbiquitousItemAtURL: url error: &mut err];
            }
        });
    }

    pub struct AvPlayerSession {
        player: *mut Object,
        item: *mut Object,
        video_output: *mut Object,
        is_video: bool,
        desired_playing: bool,
        has_started_playing: bool,
        force_next_frame: bool,
        pending_seek_target: Option<(u64, Instant)>,
    }

    impl AvPlayerSession {
        pub fn open(path: &Path, is_video: bool) -> Result<Self, String> {
            let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let c_path = CString::new(resolved.to_string_lossy().as_bytes())
                .map_err(|_| "Invalid NUL byte in media path".to_string())?;
            autoreleasepool(|| unsafe {
                let ns_path: *mut Object =
                    msg_send![class!(NSString), stringWithUTF8String: c_path.as_ptr()];
                if ns_path.is_null() {
                    return Err("Failed to create NSString for media path".into());
                }
                let url: *mut Object =
                    msg_send![class!(NSURL), fileURLWithPath: ns_path isDirectory: NO];
                if url.is_null() {
                    return Err(format!("Could not open media file {}", path.display()));
                }
                // Best-effort trigger for iCloud Drive / FileProvider CloudStorage items
                // (documented fast no-op for normal local files).
                let fm: *mut Object = msg_send![class!(NSFileManager), defaultManager];
                if !fm.is_null() {
                    let mut dl_err: *mut Object = std::ptr::null_mut();
                    let _: BOOL =
                        msg_send![fm, startDownloadingUbiquitousItemAtURL: url error: &mut dl_err];
                }

                let item: *mut Object = msg_send![class!(AVPlayerItem), playerItemWithURL: url];
                if item.is_null() {
                    return Err(format!("Could not open media file {}", path.display()));
                }
                let _: *mut Object = msg_send![item, retain];

                let mut video_output: *mut Object = std::ptr::null_mut();
                if is_video {
                    let fmt_num: *mut Object = msg_send![
                        class!(NSNumber),
                        numberWithUnsignedInt: K_CV_PIXEL_FORMAT_TYPE_32_BGRA
                    ];
                    let attrs: *mut Object = msg_send![
                        class!(NSDictionary),
                        dictionaryWithObject: fmt_num
                        forKey: kCVPixelBufferPixelFormatTypeKey
                    ];
                    let vo: *mut Object = msg_send![class!(AVPlayerItemVideoOutput), alloc];
                    let vo: *mut Object =
                        msg_send![vo, initWithPixelBufferAttributes: attrs];
                    if !vo.is_null() {
                        let _: () = msg_send![item, addOutput: vo];
                        video_output = vo;
                    }
                }

                let player: *mut Object =
                    msg_send![class!(AVPlayer), playerWithPlayerItem: item];
                if player.is_null() {
                    let _: () = msg_send![item, release];
                    if !video_output.is_null() {
                        let _: () = msg_send![video_output, release];
                    }
                    return Err("Failed to initialize AVPlayer".into());
                }
                let _: *mut Object = msg_send![player, retain];

                Ok(Self {
                    player,
                    item,
                    video_output,
                    is_video,
                    desired_playing: false,
                    has_started_playing: false,
                    force_next_frame: true,
                    pending_seek_target: None,
                })
            })
        }

        pub fn set_playing(&mut self, playing: bool) {
            self.desired_playing = playing;
            if !playing {
                self.has_started_playing = false;
            }
            autoreleasepool(|| unsafe {
                if playing {
                    // If already at end, rewind to start before playing again.
                    let snap = self.snapshot();
                    if let Some(dur) = snap.duration_ms
                        && dur > 0
                        && snap.position_ms + 150 >= dur
                    {
                        self.seek_ms_exact(0, true);
                    }
                    let _: () = msg_send![self.player, play];
                } else {
                    let _: () = msg_send![self.player, pause];
                }
            });
        }

        pub fn seek_ms_exact(&mut self, ms: u64, exact: bool) {
            self.pending_seek_target = Some((ms, Instant::now()));
            self.force_next_frame = true;
            autoreleasepool(|| unsafe {
                let target = CMTimeMake(ms.min(i64::MAX as u64) as i64, 1000);
                let tol = if exact {
                    CMTimeMake(0, 1000)
                } else {
                    CMTimeMake(50, 1000)
                };
                let _: () = msg_send![
                    self.player,
                    seekToTime: target
                    toleranceBefore: tol
                    toleranceAfter: tol
                ];
            });
        }

        pub fn poll_video_frame(&mut self) -> Option<Arc<RenderImage>> {
            if !self.is_video || self.video_output.is_null() {
                return None;
            }
            autoreleasepool(|| unsafe {
                // AVPlayerItemStatusReadyToPlay == 1
                let item_status: isize = msg_send![self.item, status];
                if item_status != 1 {
                    return None;
                }
                let now: CMTime = msg_send![self.player, currentTime];
                if now.flags & K_CM_TIME_FLAGS_VALID == 0 {
                    return None;
                }
                let has_new: BOOL =
                    msg_send![self.video_output, hasNewPixelBufferForItemTime: now];
                if has_new != YES && !self.force_next_frame {
                    return None;
                }
                let buf: *mut c_void = msg_send![
                    self.video_output,
                    copyPixelBufferForItemTime: now
                    itemTimeForDisplay: std::ptr::null_mut::<CMTime>()
                ];
                if buf.is_null() {
                    return None;
                }
                self.force_next_frame = false;
                let lock_rc = CVPixelBufferLockBaseAddress(buf, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);
                if lock_rc != 0 {
                    CVPixelBufferRelease(buf);
                    return None;
                }
                let w = CVPixelBufferGetWidth(buf);
                let h = CVPixelBufferGetHeight(buf);
                let stride = CVPixelBufferGetBytesPerRow(buf);
                let base = CVPixelBufferGetBaseAddress(buf);
                let frame_img = if !base.is_null() && w > 0 && h > 0 && stride >= w * 4 {
                    if w <= 4096 && h <= 4096 {
                        let row_bytes = w * 4;
                        let mut bgra = vec![0u8; row_bytes * h];
                        for y in 0..h {
                            let src = std::slice::from_raw_parts(base.add(y * stride), row_bytes);
                            bgra[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
                        }
                        image::RgbaImage::from_raw(w as u32, h as u32, bgra).map(|img| {
                            let frame = image::Frame::new(img);
                            Arc::new(RenderImage::new(SmallVec::from_elem(frame, 1)))
                        })
                    } else {
                        // Downsample >4096px (e.g. 8K video) cleanly into a <=4096px texture.
                        let step = w.max(h).div_ceil(4096).max(2);
                        let dw = (w / step).max(1);
                        let dh = (h / step).max(1);
                        let mut bgra = vec![0u8; dw * dh * 4];
                        for dy in 0..dh {
                            let sy = (dy * step).min(h - 1);
                            let src_row = std::slice::from_raw_parts(base.add(sy * stride), w * 4);
                            for dx in 0..dw {
                                let sx = (dx * step).min(w - 1);
                                let dst_i = (dy * dw + dx) * 4;
                                let src_i = sx * 4;
                                bgra[dst_i..dst_i + 4].copy_from_slice(&src_row[src_i..src_i + 4]);
                            }
                        }
                        image::RgbaImage::from_raw(dw as u32, dh as u32, bgra).map(|img| {
                            let frame = image::Frame::new(img);
                            Arc::new(RenderImage::new(SmallVec::from_elem(frame, 1)))
                        })
                    }
                } else {
                    None
                };
                CVPixelBufferUnlockBaseAddress(buf, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);
                CVPixelBufferRelease(buf);
                frame_img
            })
        }

        pub fn snapshot(&mut self) -> MediaPlaybackSnapshot {
            autoreleasepool(|| unsafe {
                let rate: f32 = msg_send![self.player, rate];
                // 0 = Paused, 1 = WaitingToPlayAtSpecifiedRate (cloud download/buffering!), 2 = Playing
                let time_control_status: isize = msg_send![self.player, timeControlStatus];
                let cur_t: CMTime = msg_send![self.player, currentTime];
                let dur_t: CMTime = msg_send![self.item, duration];
                let cur_s = if cur_t.flags & K_CM_TIME_FLAGS_VALID != 0 {
                    CMTimeGetSeconds(cur_t)
                } else {
                    0.0
                };
                let dur_s = if dur_t.flags & K_CM_TIME_FLAGS_VALID != 0 {
                    CMTimeGetSeconds(dur_t)
                } else {
                    f64::NAN
                };
                let raw_position_ms = if cur_s.is_finite() && cur_s >= 0.0 {
                    (cur_s * 1000.0).round() as u64
                } else {
                    0
                };
                let position_ms = if let Some((target_ms, requested_at)) = self.pending_seek_target {
                    if raw_position_ms.abs_diff(target_ms) <= 250
                        || requested_at.elapsed() > Duration::from_millis(350)
                    {
                        self.pending_seek_target = None;
                        raw_position_ms
                    } else {
                        target_ms
                    }
                } else {
                    raw_position_ms
                };
                let duration_ms = if dur_s.is_finite() && dur_s > 0.0 {
                    Some((dur_s * 1000.0).round() as u64)
                } else {
                    None
                };
                let aspect_ratio = if self.is_video {
                    let sz: CGSize = msg_send![self.item, presentationSize];
                    if sz.width.is_finite()
                        && sz.height.is_finite()
                        && sz.width >= 1.0
                        && sz.height >= 1.0
                    {
                        Some((sz.width.round() as u32, sz.height.round() as u32))
                    } else {
                        None
                    }
                } else {
                    None
                };

                // AVPlayerItemStatus: 0 = Unknown (loading), 1 = ReadyToPlay, 2 = Failed
                let item_status: isize = msg_send![self.item, status];
                let player_status: isize = msg_send![self.player, status];
                let error = if item_status == 2 || player_status == 2 {
                    let err_obj: *mut Object = if item_status == 2 {
                        msg_send![self.item, error]
                    } else {
                        msg_send![self.player, error]
                    };
                    if !err_obj.is_null() {
                        let desc: *mut Object = msg_send![err_obj, localizedDescription];
                        let utf8: *const libc::c_char = if !desc.is_null() {
                            msg_send![desc, UTF8String]
                        } else {
                            std::ptr::null()
                        };
                        if !utf8.is_null() {
                            Some(CStr::from_ptr(utf8).to_string_lossy().into_owned())
                        } else {
                            Some("Media format is not supported by macOS AVPlayer".into())
                        }
                    } else {
                        Some("Media format is not supported by macOS AVPlayer".into())
                    }
                } else {
                    None
                };

                let at_eof = duration_ms.is_some_and(|d| d > 0 && position_ms + 80 >= d);
                if time_control_status == 2 || rate > 0.01 {
                    self.has_started_playing = true;
                } else if self.desired_playing
                    && !self.has_started_playing
                    && error.is_none()
                    && item_status == 1
                    && time_control_status == 0
                    && !at_eof
                {
                    // Item finished cloud/async loading into ReadyToPlay while paused: start now!
                    let _: () = msg_send![self.player, play];
                }

                // Keep playback/pump alive while AVPlayer is buffering or materializing from
                // iCloud Drive / CloudStorage (`timeControlStatus == 1` or `item_status == 0`)!
                let waiting_for_media = self.desired_playing
                    && !at_eof
                    && (time_control_status == 1
                        || item_status == 0
                        || (!self.has_started_playing && time_control_status == 0));
                let actively_playing = (time_control_status == 2 || rate > 0.01) && !at_eof;
                let playing = error.is_none() && (actively_playing || waiting_for_media);
                if !playing {
                    self.desired_playing = false;
                }

                MediaPlaybackSnapshot {
                    playing,
                    position_ms,
                    duration_ms,
                    aspect_ratio,
                    error,
                }
            })
        }
    }

    impl Drop for AvPlayerSession {
        fn drop(&mut self) {
            autoreleasepool(|| unsafe {
                let _: () = msg_send![self.player, pause];
                let _: () =
                    msg_send![self.player, replaceCurrentItemWithPlayerItem: std::ptr::null::<Object>()];
                if !self.video_output.is_null() {
                    let _: () = msg_send![self.item, removeOutput: self.video_output];
                    let _: () = msg_send![self.video_output, release];
                }
                let _: () = msg_send![self.item, release];
                let _: () = msg_send![self.player, release];
            });
        }
    }
}

// ---------------------------------------------------------------------------
// macOS CoreAudio AudioQueue output for Ogg/Opus voice notes & audio files
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod opus_audio {
    use super::*;
    use std::ffi::c_void;
    use std::sync::Mutex;

    use superapp_files::opus::decode::{DecodedOpus, decode_ogg_opus_file};

    const K_AUDIO_FORMAT_LINEAR_PCM: u32 = 0x6C70_636D; // 'lpcm'
    const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
    const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
    const NUM_BUFFERS: usize = 3;
    const FRAMES_PER_BUFFER: usize = 2048;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AudioStreamBasicDescription {
        sample_rate: f64,
        format_id: u32,
        format_flags: u32,
        bytes_per_packet: u32,
        frames_per_packet: u32,
        bytes_per_frame: u32,
        channels_per_frame: u32,
        bits_per_channel: u32,
        reserved: u32,
    }

    #[repr(C)]
    struct AudioQueueBuffer {
        audio_data_bytes_capacity: u32,
        audio_data: *mut c_void,
        audio_data_byte_size: u32,
        user_data: *mut c_void,
        packet_description_capacity: u32,
        packet_descriptions: *mut c_void,
        packet_description_count: u32,
    }

    type AudioQueueRef = *mut c_void;
    type AudioQueueBufferRef = *mut AudioQueueBuffer;
    type AudioQueueOutputCallback =
        extern "C" fn(*mut c_void, AudioQueueRef, AudioQueueBufferRef);

    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        fn AudioQueueNewOutput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: AudioQueueOutputCallback,
            in_user_data: *mut c_void,
            in_callback_run_loop: *mut c_void,
            in_callback_run_loop_mode: *mut c_void,
            in_flags: u32,
            out_aq: *mut AudioQueueRef,
        ) -> i32;
        fn AudioQueueAllocateBuffer(
            in_aq: AudioQueueRef,
            in_buffer_byte_size: u32,
            out_buffer: *mut AudioQueueBufferRef,
        ) -> i32;
        fn AudioQueueEnqueueBuffer(
            in_aq: AudioQueueRef,
            in_buffer: AudioQueueBufferRef,
            in_num_packet_descs: u32,
            in_packet_descs: *const c_void,
        ) -> i32;
        fn AudioQueueStart(in_aq: AudioQueueRef, in_start_time: *const c_void) -> i32;
        fn AudioQueuePause(in_aq: AudioQueueRef) -> i32;
        fn AudioQueueStop(in_aq: AudioQueueRef, in_immediate: u8) -> i32;
        fn AudioQueueDispose(in_aq: AudioQueueRef, in_immediate: u8) -> i32;
    }

    struct OpusCursorState {
        /// Next sample frame index to enqueue into CoreAudio.
        cursor_frames: usize,
        /// Completed sample frames actually played out (returned by CoreAudio callbacks).
        played_frames: usize,
        /// Number of buffers containing real PCM currently queued inside CoreAudio.
        in_flight_buffers: usize,
        playing: bool,
        /// Set strictly AFTER the final real-PCM buffer finishes playing and returns to `queue_cb`!
        eof_drained: bool,
        /// Suppresses callback re-enqueue while `AudioQueueStop(q, 1)` flushes buffers on seek/drop.
        stopping: bool,
    }

    struct SharedPcm {
        decoded: DecodedOpus,
        state: Mutex<OpusCursorState>,
    }

    fn fill_pcm_buffer(
        shared: &SharedPcm,
        st: &mut OpusCursorState,
        buf_ref: AudioQueueBufferRef,
    ) -> usize {
        let total_frames = shared.decoded.samples.len() / 2;
        let buf = unsafe { &mut *buf_ref };
        let out_floats = unsafe {
            std::slice::from_raw_parts_mut(buf.audio_data as *mut f32, FRAMES_PER_BUFFER * 2)
        };
        let cur = st.cursor_frames;
        let take = FRAMES_PER_BUFFER.min(total_frames.saturating_sub(cur));
        if take == 0 {
            return 0;
        }
        let src = &shared.decoded.samples[cur * 2..(cur + take) * 2];
        out_floats[..take * 2].copy_from_slice(src);
        buf.audio_data_byte_size = (take * 2 * std::mem::size_of::<f32>()) as u32;
        st.cursor_frames = cur + take;
        take
    }

    extern "C" fn queue_cb(
        user_data: *mut c_void,
        aq: AudioQueueRef,
        buf_ref: AudioQueueBufferRef,
    ) {
        if user_data.is_null() || buf_ref.is_null() {
            return;
        }
        let shared = unsafe { &*(user_data as *const SharedPcm) };
        let total_frames = shared.decoded.samples.len() / 2;
        let buf_frames =
            unsafe { (*buf_ref).audio_data_byte_size as usize } / (2 * std::mem::size_of::<f32>());

        let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.stopping {
            st.in_flight_buffers = st.in_flight_buffers.saturating_sub(1);
            return;
        }
        // Account for the buffer that just finished playing out of the speaker.
        st.played_frames = st.played_frames.saturating_add(buf_frames).min(total_frames);
        st.in_flight_buffers = st.in_flight_buffers.saturating_sub(1);

        if !st.playing {
            return;
        }
        let take = fill_pcm_buffer(shared, &mut st, buf_ref);
        if take > 0 {
            st.in_flight_buffers += 1;
            drop(st);
            unsafe {
                let _ = AudioQueueEnqueueBuffer(aq, buf_ref, 0, std::ptr::null());
            }
        } else if st.in_flight_buffers == 0 {
            // Every single real-PCM buffer has now played out and been returned by CoreAudio!
            st.playing = false;
            st.eof_drained = true;
        }
    }

    pub struct OpusQueuePlayer {
        queue: AudioQueueRef,
        buffers: Vec<AudioQueueBufferRef>,
        shared: Box<SharedPcm>,
        started: bool,
        primed: bool,
    }

    impl OpusQueuePlayer {
        pub fn open(path: &Path) -> Result<Self, String> {
            let decoded = decode_ogg_opus_file(path)?;
            Self::from_decoded(decoded)
        }

        pub fn from_decoded(decoded: DecodedOpus) -> Result<Self, String> {
            let mut shared = Box::new(SharedPcm {
                decoded,
                state: Mutex::new(OpusCursorState {
                    cursor_frames: 0,
                    played_frames: 0,
                    in_flight_buffers: 0,
                    playing: false,
                    eof_drained: false,
                    stopping: false,
                }),
            });
            let desc = AudioStreamBasicDescription {
                sample_rate: shared.decoded.sample_rate as f64,
                format_id: K_AUDIO_FORMAT_LINEAR_PCM,
                format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED,
                bytes_per_packet: 8,
                frames_per_packet: 1,
                bytes_per_frame: 8,
                channels_per_frame: 2,
                bits_per_channel: 32,
                reserved: 0,
            };
            let mut queue: AudioQueueRef = std::ptr::null_mut();
            let rc = unsafe {
                AudioQueueNewOutput(
                    &desc,
                    queue_cb,
                    (&mut *shared as *mut SharedPcm) as *mut c_void,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                    &mut queue,
                )
            };
            if rc != 0 || queue.is_null() {
                return Err(format!("CoreAudio AudioQueueNewOutput failed ({rc})"));
            }
            let buf_bytes = (FRAMES_PER_BUFFER * 2 * std::mem::size_of::<f32>()) as u32;
            let mut buffers = Vec::with_capacity(NUM_BUFFERS);
            for _ in 0..NUM_BUFFERS {
                let mut buf_ref: AudioQueueBufferRef = std::ptr::null_mut();
                let alloc_rc = unsafe { AudioQueueAllocateBuffer(queue, buf_bytes, &mut buf_ref) };
                if alloc_rc == 0 && !buf_ref.is_null() {
                    buffers.push(buf_ref);
                }
            }
            if buffers.is_empty() {
                unsafe {
                    let _ = AudioQueueDispose(queue, 1);
                }
                return Err("CoreAudio AudioQueueAllocateBuffer failed".into());
            }
            Ok(Self {
                queue,
                buffers,
                shared,
                started: false,
                primed: false,
            })
        }

        fn flush_and_reset_queue(&mut self) {
            {
                let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.stopping = true;
            }
            unsafe {
                let _ = AudioQueueStop(self.queue, 1);
            }
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.in_flight_buffers = 0;
            st.stopping = false;
            self.started = false;
            self.primed = false;
        }

        /// Primes `self.buffers` directly with real decoded PCM samples starting at `cursor_frames`
        /// (zero silent priming buffers — short <128ms clips play completely with zero cutoff!).
        fn prime_pcm_buffers(&mut self) -> bool {
            let mut to_enqueue: Vec<AudioQueueBufferRef> = Vec::with_capacity(self.buffers.len());
            {
                let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                for &buf_ref in &self.buffers {
                    if fill_pcm_buffer(&self.shared, &mut st, buf_ref) > 0 {
                        st.in_flight_buffers += 1;
                        to_enqueue.push(buf_ref);
                    } else {
                        break;
                    }
                }
            }
            for buf_ref in &to_enqueue {
                unsafe {
                    let _ = AudioQueueEnqueueBuffer(self.queue, *buf_ref, 0, std::ptr::null());
                }
            }
            self.primed = !to_enqueue.is_empty();
            self.primed
        }

        pub fn set_playing(&mut self, playing: bool) {
            if playing {
                let total_frames = self.shared.decoded.samples.len() / 2;
                let need_reprime = {
                    let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.eof_drained || st.played_frames >= total_frames {
                        st.cursor_frames = 0;
                        st.played_frames = 0;
                        st.eof_drained = false;
                        true
                    } else {
                        !self.primed
                    }
                };
                if need_reprime {
                    self.flush_and_reset_queue();
                    {
                        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.playing = true;
                        st.eof_drained = false;
                    }
                    if !self.prime_pcm_buffers() {
                        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.playing = false;
                        st.eof_drained = true;
                        return;
                    }
                } else {
                    let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.playing = true;
                }
                let _ = unsafe { AudioQueueStart(self.queue, std::ptr::null()) };
                self.started = true;
            } else {
                {
                    let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.playing = false;
                }
                if self.started {
                    let _ = unsafe { AudioQueuePause(self.queue) };
                    self.started = false;
                }
            }
        }

        pub fn seek_ms(&mut self, ms: u64) {
            let total_frames = self.shared.decoded.samples.len() / 2;
            let target_frame =
                (((ms as u128 * self.shared.decoded.sample_rate as u128) / 1000) as usize)
                    .min(total_frames);
            let was_playing = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .playing;
            // Flush pre-seek buffered audio immediately so seeking has zero latency lag.
            if self.primed || self.started {
                self.flush_and_reset_queue();
            }
            {
                let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.cursor_frames = target_frame;
                st.played_frames = target_frame;
                st.eof_drained = target_frame >= total_frames;
                st.playing = was_playing && !st.eof_drained;
            }
            if was_playing && target_frame < total_frames && self.prime_pcm_buffers() {
                let _ = unsafe { AudioQueueStart(self.queue, std::ptr::null()) };
                self.started = true;
            }
        }

        pub fn snapshot(&mut self) -> MediaPlaybackSnapshot {
            let (played_frames, playing, eof_drained) = {
                let st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                (st.played_frames as u64, st.playing, st.eof_drained)
            };
            // Stop CoreAudio ONLY after the final real-PCM buffer has drained through the speaker!
            if eof_drained && (self.started || self.primed) {
                self.flush_and_reset_queue();
            }
            let sr = self.shared.decoded.sample_rate.max(1) as u64;
            let position_ms = (played_frames * 1000) / sr;
            MediaPlaybackSnapshot {
                playing,
                position_ms: pos_ms_clamp(position_ms, self.shared.decoded.duration_ms),
                duration_ms: Some(self.shared.decoded.duration_ms),
                aspect_ratio: None,
                error: None,
            }
        }
    }

    fn pos_ms_clamp(pos: u64, dur: u64) -> u64 {
        if dur > 0 { pos.min(dur) } else { pos }
    }

    impl Drop for OpusQueuePlayer {
        fn drop(&mut self) {
            {
                let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.playing = false;
                st.stopping = true;
            }
            unsafe {
                let _ = AudioQueueStop(self.queue, 1);
                let _ = AudioQueueDispose(self.queue, 1);
            }
        }
    }
}
