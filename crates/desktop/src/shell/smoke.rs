//! Native macOS Metal + CoreText `--smoke-window` self-test (Layer 4).
//!
//! Opens a real GPU-accelerated GPUI window with ZERO Keychain/network access, generates real
//! local PNGs (including a Vermilion swatch, a 64x4600 >4096px tall PNG, and 24 atlas PNGs),
//! drives real `uniform_list` scroll + rich multi-image rendering on the real Metal renderer,
//! verifies nonzero layout & scroll physics, cleans up temp files, and exits cleanly in <3s.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Keystroke, Window};
use superapp_core::{
    Align, DocBlock, DocMode, MailFolder, MailHydration, MailMessageRecord, MailThreadRecord,
    NavTarget, RichDoc, ShellState,
};

use super::SuperappShell;
use super::deps::{AnimMode, MailRuntimeMode, OsHooks, ShellDeps};

struct NoopSmokeOsHooks;

impl OsHooks for NoopSmokeOsHooks {
    fn open_url(&self, _url: &str) {}
    fn open_file(&self, _path: &std::path::Path) {}
    fn open_attachment_safely(&self, _path: &std::path::Path) {}
    fn pick_attachment_dialog(&self) -> Option<PathBuf> {
        None
    }
    fn drain_pending_mailto_urls(&self) -> Vec<String> {
        Vec::new()
    }
    fn is_control_key_currently_pressed(&self) -> Option<bool> {
        Some(false)
    }
    fn copy_sensitive_local_only(&self, text: &str) -> Result<Vec<u8>, String> {
        Ok(superapp_storage::sync_meta::sha256_bytes(text.as_bytes()).to_vec())
    }
    fn clear_clipboard_if_sha256_matches(&self, _expected_sha256: &[u8]) {}
}

/// Minimal zero-dependency valid RGBA PNG encoder (stored DEFLATE blocks) for `--smoke-window`
/// so production desktop builds need ZERO extra `image` crate dependency.
fn write_solid_png(path: &std::path::Path, width: u32, height: u32, rgba: [u8; 4]) -> std::io::Result<()> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn adler32(data: &[u8]) -> u32 {
        const MOD: u32 = 65521;
        let mut a: u32 = 1;
        let mut b: u32 = 0;
        for &byte in data {
            a = (a + byte as u32) % MOD;
            b = (b + a) % MOD;
        }
        (b << 16) | a
    }

    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let crc_start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let crc = crc32(&out[crc_start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let row_bytes = 1 + (width as usize) * 4;
    let mut row = Vec::with_capacity(row_bytes);
    row.push(0); // filter type 0 (None)
    for _ in 0..width {
        row.extend_from_slice(&rgba);
    }
    let mut raw = Vec::with_capacity(row_bytes * (height as usize));
    for _ in 0..height {
        raw.extend_from_slice(&row);
    }

    // Wrap raw scanlines in valid zlib stream using uncompressed DEFLATE blocks (max 65535 bytes each).
    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.push(0x78); // CMF: deflate, 32K window
    zlib.push(0x01); // FLG: no dict, check bits valid (0x7801 % 31 == 0)
    let mut offset = 0;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65535);
        let is_final = offset + chunk_len >= raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len16 = chunk_len as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &zlib);
    push_chunk(&mut png, b"IEND", &[]);
    std::fs::write(path, png)
}

pub fn build_smoke_shell(window: &mut Window, cx: &mut Context<SuperappShell>) -> SuperappShell {
    let tmp_dir = std::env::temp_dir().join(format!("superapp-smoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create smoke temp dir");

    let swatch_path = tmp_dir.join("vermilion-swatch.png");
    write_solid_png(&swatch_path, 160, 120, [0xD9, 0x38, 0x1E, 0xFF]).expect("write swatch png");

    // >4096px tall PNG exercises Metal texture/atlas height handling cleanly!
    let tall_path = tmp_dir.join("tall-4600.png");
    write_solid_png(&tall_path, 64, 4600, [0x1A, 0x56, 0xDB, 0xFF]).expect("write tall png");

    let mut blocks = vec![
        DocBlock::Image {
            hash: "smoke-swatch".into(),
            source_url: None,
            local_path: Some(swatch_path.to_string_lossy().into_owned()),
            alt: "Vermilion Swatch".into(),
            width: Some(160),
            height: Some(120),
            link: None,
            align: Align::Left,
            is_avatar: false,
            failed: false,
        },
        DocBlock::Image {
            hash: "smoke-tall".into(),
            source_url: None,
            local_path: Some(tall_path.to_string_lossy().into_owned()),
            alt: "Tall 4600px Image".into(),
            width: Some(64),
            height: Some(4600),
            link: None,
            align: Align::Left,
            is_avatar: false,
            failed: false,
        },
    ];
    for i in 0..24u32 {
        let p = tmp_dir.join(format!("tile-{i:02}.png"));
        let shade = (32 + i * 7) as u8;
        write_solid_png(&p, 96, 64, [shade, shade, shade, 0xFF]).expect("write tile png");
        blocks.push(DocBlock::Image {
            hash: format!("smoke-tile-{i:02}"),
            source_url: None,
            local_path: Some(p.to_string_lossy().into_owned()),
            alt: format!("Tile {i:02}"),
            width: Some(96),
            height: Some(64),
            link: None,
            align: Align::Left,
            is_avatar: false,
            failed: false,
        });
    }

    let mut state = ShellState::demo();
    let mut hydration = MailHydration::default();
    for i in 0..200 {
        let rich_doc = if i == 0 {
            Some(RichDoc {
                mode: DocMode::Reader,
                fallback_note: None,
                blocks: blocks.clone(),
            })
        } else {
            None
        };
        hydration.threads.push(MailThreadRecord {
            id: format!("smoke:t:{i:04}"),
            account_id: "smoke".into(),
            account_label: "Smoke".into(),
            remote_thread_id: format!("rt-{i:04}"),
            folder: MailFolder::Inbox,
            subject: format!("Smoke Window Thread #{i:04}"),
            snippet: format!("Metal + CoreText native smoke check row {i:04}"),
            from_name: "Smoke Runner".into(),
            from_email: "smoke@example.com".into(),
            last_message_at: 1_730_000_000_000 - (i as i64) * 60_000,
            time_label: "12:00".into(),
            unread: i < 5,
            starred: i == 0,
            has_attachments: false,
            has_draft: false,
            message_count: 1,
            messages_loaded: true,
            messages: vec![MailMessageRecord {
                id: format!("smoke:m:{i:04}"),
                thread_id: format!("smoke:t:{i:04}"),
                account_id: "smoke".into(),
                remote_message_id: format!("rm-{i:04}"),
                rfc_message_id: None,
                in_reply_to: None,
                references: None,
                from_name: "Smoke Runner".into(),
                from_email: "smoke@example.com".into(),
                reply_to: None,
                to: vec!["me@example.com".into()],
                cc: vec![],
                date_ms: 1_730_000_000_000 - (i as i64) * 60_000,
                date_label: "12:00".into(),
                unread: i < 5,
                starred: i == 0,
                is_draft: false,
                body_plain: "Native Metal smoke body.".into(),
                has_html: rich_doc.is_some(),
                reader_doc: rich_doc,
                original_doc: None,
                attachments: vec![],
                inline_parts: vec![],
                list_unsubscribe: None,
                list_unsubscribe_post: None,
            }],
        });
    }
    state.apply_mail_hydration(hydration);

    let deps = ShellDeps {
        initial_state: state,
        restored_host: superapp_core::RestoredHostState::default(),
        workspace_state_db: None,
        #[cfg(feature = "test-harness")]
        test_expected_live_engines: None,
        mail_mode: MailRuntimeMode::Disabled,
        calendar_mode: super::deps::CalendarRuntimeMode::Disabled,
        rss_mode: super::deps::RssRuntimeMode::Disabled,
        agent_mode: super::deps::AgentRuntimeMode::Disabled,
        custom_panel_mode: super::deps::CustomPanelRuntimeMode::Disabled,
        notes_mode: super::deps::NotesRuntimeMode::Disabled,
        sync_mode: super::deps::SyncRuntimeMode::Disabled,
        terminal_mode: super::deps::TerminalRuntimeMode::Demo,
        files_mode: super::deps::FilesRuntimeMode::Disabled,
        os_hooks: Arc::new(NoopSmokeOsHooks),
        anim_mode: AnimMode::Instant,
        bench_overview: false,
        bench_sidebar: false,
        perf_log: false,
    };

    let shell = SuperappShell::new_with_deps(window, cx, deps);
    let win_handle = window.window_handle();

    // Drive real Metal + CoreText native NSEvent keyboard dispatch, layout/paint, pixel/atlas
    // verification, and clean exit (fail-closed on ANY missing image/pixel/scroll/key check)!
    cx.spawn(async move |this, cx| {
        let fail_and_exit = |tmp: &std::path::Path, msg: String| -> ! {
            let _ = std::fs::remove_dir_all(tmp);
            eprintln!("SMOKE_WINDOW_FAIL: {msg}");
            std::process::exit(1);
        };

        // 1. Wait for initial layout frame (bounded 1.5s)
        let mut initial_ready = false;
        for _ in 0..50 {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            let _ = win_handle.update(cx, |_, window, _| {
                window.refresh();
            });
            if let Ok(ok) = this.update(cx, |shell, _| {
                shell.last_viewport_width >= 200.0 && shell.last_viewport_height >= 200.0
            }) && ok
            {
                initial_ready = true;
                break;
            }
        }
        if !initial_ready {
            fail_and_exit(&tmp_dir, "window never completed initial layout".into());
        }

        // Helper: send a real macOS NSEvent keyDown directly into GPUIView (falling back to
        // `window.dispatch_keystroke` on non-macOS). Runs outside `cx.update` so `App` is never
        // borrowed re-entrantly!
        let send_key = |chars: &str, key_code: u16, cx: &mut gpui::AsyncApp| -> bool {
            if crate::macos::dispatch_native_key_down(chars, key_code) {
                return true;
            }
            let Ok(ks) = Keystroke::parse(chars) else {
                return false;
            };
            win_handle
                .update(cx, |_, window, cx| {
                    window.dispatch_keystroke(ks, cx);
                })
                .is_ok()
        };

        // 2. Drive real native NSEvent `j` (25x), `k` (1x), and `m` (2x toggle) on the live Metal window!
        // macOS virtual keycodes: j=38, k=40, m=46.
        for _ in 0..25 {
            if !send_key("j", 38, cx) {
                fail_and_exit(&tmp_dir, "failed to dispatch native j keyDown".into());
            }
        }
        if !send_key("k", 40, cx) {
            fail_and_exit(&tmp_dir, "failed to dispatch native k keyDown".into());
        }

        // Let GPUI settle uniform_list prepaint after deferred scroll_to_item.
        let mut scroll_settled = None;
        for _ in 0..40 {
            let _ = win_handle.update(cx, |_, window, _| {
                window.refresh();
            });
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            if let Ok(m) = this.update(cx, |shell, _| {
                let inbox_pid = shell.state.loci[0].main.panels[0];
                let cursor_idx = shell
                    .state
                    .panels
                    .get(&inbox_pid)
                    .and_then(|p| p.list_state())
                    .map(|l| l.cursor_index)
                    .unwrap_or(9999);
                let handle = shell.list_scroll_handle(inbox_pid);
                let inner = handle.0.borrow();
                let deferred_still_pending = inner.deferred_scroll_to_item.is_some();
                let off_y: f32 = inner.base_handle.offset().y.into();
                let max_h: f32 = inner.base_handle.max_offset().height.into();
                drop(inner);
                (
                    shell.last_viewport_width,
                    shell.last_viewport_height,
                    off_y,
                    max_h,
                    cursor_idx,
                    deferred_still_pending,
                )
            }) {
                scroll_settled = Some(m);
                if !m.5 && m.3 >= 500.0 && m.2 < -50.0 {
                    break;
                }
            }
        }

        let Some((vw, vh, off_y, max_h, cursor_idx, deferred_still_pending)) = scroll_settled
        else {
            fail_and_exit(&tmp_dir, "shell dropped early before scroll check".into());
        };
        if cursor_idx != 24 {
            fail_and_exit(
                &tmp_dir,
                format!("expected cursor=24 after 25x j + 1x k native NSEvents, got {cursor_idx}"),
            );
        }
        if vw < 200.0 || vh < 200.0 {
            fail_and_exit(&tmp_dir, format!("invalid viewport {vw}x{vh}"));
        }
        if max_h < 500.0 || off_y > -50.0 {
            fail_and_exit(
                &tmp_dir,
                format!(
                    "list did not scroll on Metal window (off_y={off_y}, max_h={max_h}, cursor={cursor_idx}, deferred_pending={deferred_still_pending})"
                ),
            );
        }

        // Verify native `m` keyDown toggles unread false -> true -> false on row #24 (`smoke:t:0024`)!
        let unread_before = this
            .update(cx, |shell, _| {
                shell
                    .state
                    .store
                    .mail
                    .threads
                    .iter()
                    .find(|t| t.id == "smoke:t:0024")
                    .map(|t| t.unread)
            })
            .ok()
            .flatten();
        if unread_before != Some(false) {
            fail_and_exit(
                &tmp_dir,
                format!("expected smoke:t:0024 initially read (false), got {unread_before:?}"),
            );
        }
        if !send_key("m", 46, cx) {
            fail_and_exit(&tmp_dir, "failed to dispatch first native m keyDown".into());
        }
        let unread_after_m1 = this
            .update(cx, |shell, _| {
                shell
                    .state
                    .store
                    .mail
                    .threads
                    .iter()
                    .find(|t| t.id == "smoke:t:0024")
                    .map(|t| t.unread)
            })
            .ok()
            .flatten();
        if unread_after_m1 != Some(true) {
            fail_and_exit(
                &tmp_dir,
                format!("native `m` did not mark smoke:t:0024 unread: got {unread_after_m1:?}"),
            );
        }
        if !send_key("m", 46, cx) {
            fail_and_exit(&tmp_dir, "failed to dispatch second native m keyDown".into());
        }
        let unread_after_m2 = this
            .update(cx, |shell, _| {
                shell
                    .state
                    .store
                    .mail
                    .threads
                    .iter()
                    .find(|t| t.id == "smoke:t:0024")
                    .map(|t| t.unread)
            })
            .ok()
            .flatten();
        if unread_after_m2 != Some(false) {
            fail_and_exit(
                &tmp_dir,
                format!("second native `m` did not mark smoke:t:0024 read: got {unread_after_m2:?}"),
            );
        }

        // 3. Open Thread #0 with 26 local PNGs (Vermilion swatch + 64x4600 Signal Blue + 24 grayscale tiles)
        if this
            .update(cx, |shell, cx| {
                let inbox_pid = shell.state.loci[0].main.panels[0];
                shell.state.open_child_from(
                    inbox_pid,
                    NavTarget::new("mail.thread", "smoke:t:0000", "Smoke Thread"),
                    false,
                );
                shell.animate_camera_to_focus();
                shell.notify_state_changed(cx);
            })
            .is_err()
        {
            fail_and_exit(&tmp_dir, "shell dropped before opening smoke thread".into());
        }

        // 4. Poll Metal `window.last_painted_images()` up to 3.0s until all 26 PNGs are decoded,
        //    uploaded into MetalAtlas, and painted into the live GPUI Frame, THEN perform a real
        //    GPU Metal framebuffer pixel readback of the visible Vermilion swatch!
        let mut painted_images: Vec<gpui::PresentedImageInfo> = Vec::new();
        for _ in 0..60 {
            let _ = win_handle.update(cx, |_, window, _| {
                window.refresh();
            });
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            if let Ok(imgs) = win_handle.update(cx, |_, window, _| {
                window.last_painted_images().to_vec()
            }) {
                painted_images = imgs;
                if painted_images.len() >= 26 {
                    break;
                }
            }
        }

        // Verify exact decoded BGRA pixel & uploaded Metal atlas tile dimensions!
        // Vermilion RGBA [0xD9, 0x38, 0x1E, 0xFF] -> Metal BGRA8 [0x1E, 0x38, 0xD9, 0xFF]
        let vermilion_info = painted_images.iter().find(|info| {
            let visible = info.bounds.intersects(&info.clip_bounds);
            info.tile_size.width.0 == 160
                && info.tile_size.height.0 == 120
                && info.center_pixel_bgra == [0x1E, 0x38, 0xD9, 0xFF]
                && visible
        });
        let Some(vermilion_info) = vermilion_info else {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            eprintln!(
                "SMOKE_WINDOW_FAIL: Vermilion 160x120 swatch (BGRA [0x1E,0x38,0xD9,0xFF], visible inside clip) NOT found in {} Metal-painted images!",
                painted_images.len()
            );
            std::process::exit(1);
        };

        // Perform REAL GPU Metal framebuffer readback at the visible center of the Vermilion swatch!
        // Executes the exact Metal `draw_primitives` pipeline (`draw_polychrome_sprites`, shaders,
        // MetalAtlas sampling, clip masks) into a readable BGRA8Unorm texture and reads the pixel!
        let vis = vermilion_info.bounds.intersect(&vermilion_info.clip_bounds);
        let swatch_center = gpui::point(
            vis.origin.x + vis.size.width / 2.0,
            vis.origin.y + vis.size.height / 2.0,
        );
        let gpu_readback = win_handle
            .update(cx, |_, window, _| {
                window.read_rendered_pixel_bgra(swatch_center)
            })
            .ok()
            .flatten();

        // Clean up temp PNGs AFTER GPU decode/paint & Metal readback complete.
        let _ = std::fs::remove_dir_all(&tmp_dir);

        if painted_images.len() < 26 {
            eprintln!(
                "SMOKE_WINDOW_FAIL: expected >=26 Metal-painted images, got {}",
                painted_images.len()
            );
            std::process::exit(1);
        }

        // Verify every painted image has valid opacity, positive tile_size, and positive bounds.
        for (idx, info) in painted_images.iter().enumerate() {
            let bw: f32 = info.bounds.size.width.into();
            let bh: f32 = info.bounds.size.height.into();
            if info.opacity < 0.99 || info.tile_size.width.0 <= 0 || info.tile_size.height.0 <= 0 || bw <= 0.0 || bh <= 0.0 {
                eprintln!(
                    "SMOKE_WINDOW_FAIL: painted image #{idx} invalid (opacity={}, tile={}x{}, bounds={bw:.1}x{bh:.1})",
                    info.opacity, info.tile_size.width.0, info.tile_size.height.0
                );
                std::process::exit(1);
            }
        }

        let Some(gpu_bgra) = gpu_readback else {
            eprintln!(
                "SMOKE_WINDOW_FAIL: Metal GPU framebuffer readback returned None at center ({:?})",
                swatch_center
            );
            std::process::exit(1);
        };
        let expected_vermilion = [0x1Eu8, 0x38, 0xD9, 0xFF];
        let channel_match = gpu_bgra
            .iter()
            .zip(expected_vermilion.iter())
            .all(|(&got, &exp)| got.abs_diff(exp) <= 2);
        if !channel_match {
            eprintln!(
                "SMOKE_WINDOW_FAIL: Metal GPU framebuffer readback at Vermilion swatch center returned BGRA {:02x?} (expected ~{:02x?}) — polychrome sprite rendering failed!",
                gpu_bgra, expected_vermilion
            );
            std::process::exit(1);
        }

        // Tall 64x4600 Signal Blue RGBA [0x1A, 0x56, 0xDB, 0xFF] -> Metal BGRA8 [0xDB, 0x56, 0x1A, 0xFF]
        let tall_ok = painted_images.iter().any(|info| {
            info.tile_size.width.0 == 64
                && info.tile_size.height.0 == 4600
                && info.center_pixel_bgra == [0xDB, 0x56, 0x1A, 0xFF]
        });
        if !tall_ok {
            eprintln!(
                "SMOKE_WINDOW_FAIL: Tall 64x4600 Signal Blue PNG (BGRA [0xDB,0x56,0x1A,0xFF]) NOT found in {} Metal-painted images!",
                painted_images.len()
            );
            std::process::exit(1);
        }

        // Verify all 24 distinct grayscale 96x64 tiles were decoded & uploaded with exact pixel values!
        let mut tiles_verified = 0usize;
        for i in 0..24u32 {
            let shade = (32 + i * 7) as u8;
            if painted_images.iter().any(|info| {
                info.tile_size.width.0 == 96
                    && info.tile_size.height.0 == 64
                    && info.center_pixel_bgra == [shade, shade, shade, 0xFF]
            }) {
                tiles_verified += 1;
            }
        }
        if tiles_verified != 24 {
            eprintln!(
                "SMOKE_WINDOW_FAIL: expected 24/24 distinct grayscale 96x64 tiles verified, got {tiles_verified}/24"
            );
            std::process::exit(1);
        }

        // Verify bundled terminal fonts (`Geist Mono`, `Symbols Nerd Font Mono`, `Noto Sans Symbols 2`)
        // load, resolve, and shape real `nvim` BMP + astral-plane Nerd Font v3 icons through macOS CoreText,
        // while preserving macOS default CJK/Emoji system fallbacks (`open_type.rs`).
        let nerd_check = win_handle
            .update(cx, |_, window, cx| -> Result<usize, String> {
                use crate::fonts::{GlyphFontChoice, ResolvedTerminalFonts, TERMINAL_FONT_SIZE_PX};
                let fonts = ResolvedTerminalFonts::cached(window, cx);
                let nerd_id = fonts.nerd_id.ok_or_else(|| {
                    "Symbols Nerd Font Mono failed to load in MacTextSystem (nerd_id=None)".to_string()
                })?;
                if fonts.symbols_id.is_none() {
                    return Err("Noto Sans Symbols 2 failed to load in MacTextSystem (symbols_id=None)".to_string());
                }
                let ts = window.text_system();
                let probes = [
                    '\u{E7A8}',  // Rust devicon
                    '\u{E62B}',  // Neovim icon
                    '\u{F115}',  // Open folder icon
                    '\u{E725}',  // Git branch icon
                    '\u{EA60}',  // Codicon
                    '\u{F024B}', // Astral-plane Material Design v3 folder
                    '\u{F0214}', // Astral-plane Material Design v3 file
                ];
                for ch in probes {
                    let (chosen, kind) = fonts.font_for_char(window, ch, false, false);
                    if kind != GlyphFontChoice::Nerd {
                        return Err(format!(
                            "expected GlyphFontChoice::Nerd for U+{:04X}, got {:?}",
                            ch as u32, kind
                        ));
                    }
                    let text = ch.to_string();
                    let run = gpui::TextRun {
                        len: text.len(),
                        font: chosen.clone(),
                        color: gpui::rgb(0x111111).into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped = ts.shape_line(
                        text.into(),
                        gpui::px(TERMINAL_FONT_SIZE_PX),
                        &[run],
                        None,
                    );
                    if shaped.runs.len() != 1
                        || shaped.runs[0].font_id != nerd_id
                        || shaped.runs[0].glyphs.is_empty()
                        || format!("{:?}", shaped.runs[0].glyphs[0].id) == "GlyphId(0)"
                    {
                        return Err(format!(
                            "Nerd icon U+{:04X} failed CoreText shaping (runs={}, expected font_id={:?}, first={:?})",
                            ch as u32,
                            shaped.runs.len(),
                            nerd_id,
                            shaped.runs.first().and_then(|r| r.glyphs.first()).map(|g| g.id)
                        ));
                    }
                }
                // Verify macOS system fallback cascade is preserved on `Geist Mono` (CJK `'漢'`).
                let cjk = "漢";
                let cjk_run = gpui::TextRun {
                    len: cjk.len(),
                    font: fonts.regular.clone(),
                    color: gpui::rgb(0x111111).into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped_cjk = ts.shape_line(
                    cjk.into(),
                    gpui::px(TERMINAL_FONT_SIZE_PX),
                    &[cjk_run],
                    None,
                );
                if shaped_cjk.runs.is_empty()
                    || shaped_cjk.runs[0].font_id == fonts.regular_id
                    || shaped_cjk.runs[0].glyphs.is_empty()
                    || format!("{:?}", shaped_cjk.runs[0].glyphs[0].id) == "GlyphId(0)"
                {
                    return Err("macOS CJK system fallback broken on terminal primary font".to_string());
                }
                Ok(probes.len())
            })
            .unwrap_or_else(|e| Err(format!("window update failed during nerd font check: {e}")));

        let nerd_count = match nerd_check {
            Ok(n) => n,
            Err(msg) => {
                eprintln!("SMOKE_WINDOW_FAIL: {msg}");
                std::process::exit(1);
            }
        };

        let _ = this.update(cx, |_shell, cx| {
            println!(
                "SMOKE_WINDOW_OK: viewport={vw:.0}x{vh:.0} list_off_y={off_y:.1} max_h={max_h:.1} cursor={cursor_idx} m_toggle=ok painted_images={} vermilion=160x120 gpu_readback_bgra={:02x}{:02x}{:02x}{:02x} tall_tile=64x4600 tiles={tiles_verified}/24 nerd_fonts={nerd_count}/{nerd_count}",
                painted_images.len(),
                gpu_bgra[0],
                gpu_bgra[1],
                gpu_bgra[2],
                gpu_bgra[3]
            );
            cx.quit();
        });
    })
    .detach();

    shell
}
