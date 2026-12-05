//! macOS Ogg/Opus software decoder for `.ogg` / `.oga` / `.opus` audio files (which macOS
//! AVFoundation does not play natively; Android `MediaPlayer` decodes Opus natively).

#[cfg(target_os = "macos")]
pub mod decode {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use ogg::PacketReader;
    use opus::{Channels, Decoder};

    /// Maximum decoded PCM budget (~96 MiB of 48 kHz stereo f32 ~= ~4m10s of audio).
    const MAX_PCM_SAMPLES: usize = 24 * 1024 * 1024;
    /// Maximum raw Ogg/Opus file size accepted for in-memory decode (64 MiB).
    const MAX_RAW_OPUS_BYTES: u64 = 64 * 1024 * 1024;
    const OPUS_SAMPLE_RATE: u32 = 48_000;

    /// Decoded interleaved stereo 48 kHz f32 PCM audio ready for CoreAudio playback.
    #[derive(Clone, Debug)]
    pub struct DecodedOpus {
        pub sample_rate: u32,
        pub channels: u16,
        pub samples: Vec<f32>,
        pub duration_ms: u64,
    }

    /// Decodes an Ogg Opus file into 48 kHz interleaved stereo `f32` PCM.
    /// Rejects non-regular files, oversized streams, or audio exceeding the 96 MiB PCM budget
    /// explicitly rather than silently truncating playback.
    pub fn decode_ogg_opus_file(path: &Path) -> Result<DecodedOpus, String> {
        decode_ogg_opus_file_cancellable(path, None)
    }

    /// Cancellable variant of `decode_ogg_opus_file` checking `cancel` on every Ogg packet so
    /// rapid Play/Pause/Play never piles up concurrent 96 MiB decodes.
    pub fn decode_ogg_opus_file_cancellable(
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<DecodedOpus, String> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a regular audio file", path.display()));
        }
        if meta.len() > MAX_RAW_OPUS_BYTES {
            return Err("Ogg/Opus file exceeds 64 MB inline playback limit — use Open".into());
        }
        let mut reader = PacketReader::new(file);
        let mut decoder: Option<Decoder> = None;
        let mut pre_skip: usize = 0;
        let mut input_channels: usize = 2;
        let mut out_stereo: Vec<f32> = Vec::new();
        let mut frame_buf = vec![0.0f32; 5760 * 2]; // Max 120ms @ 48 kHz stereo

        while let Some(pkt) = reader
            .read_packet()
            .map_err(|e| format!("invalid Ogg stream: {e}"))?
        {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            let data = pkt.data;
            if data.starts_with(b"OpusHead") && data.len() >= 19 {
                let ch = data[9];
                input_channels = if ch <= 1 { 1 } else { 2 };
                pre_skip = u16::from_le_bytes([data[10], data[11]]) as usize;
                let opus_ch = if input_channels == 1 {
                    Channels::Mono
                } else {
                    Channels::Stereo
                };
                decoder = Some(
                    Decoder::new(OPUS_SAMPLE_RATE, opus_ch)
                        .map_err(|e| format!("opus init failed: {e}"))?,
                );
                continue;
            }
            if data.starts_with(b"OpusTags") {
                continue;
            }
            let Some(dec) = decoder.as_mut() else {
                continue;
            };
            let decoded_frames = dec
                .decode_float(&data, &mut frame_buf, false)
                .map_err(|e| format!("opus decode error: {e}"))?;
            let skip = pre_skip.min(decoded_frames);
            pre_skip -= skip;
            let usable = decoded_frames - skip;
            if input_channels == 1 {
                for i in 0..usable {
                    let s = frame_buf[skip + i];
                    out_stereo.push(s);
                    out_stereo.push(s);
                }
            } else {
                let start = skip * 2;
                let end = decoded_frames * 2;
                out_stereo.extend_from_slice(&frame_buf[start..end]);
            }
            if out_stereo.len() > MAX_PCM_SAMPLES {
                return Err(
                    "Audio exceeds 4-minute inline Ogg/Opus limit — press Open to play in system app"
                        .into(),
                );
            }
        }

        if decoder.is_none() || out_stereo.is_empty() {
            return Err("file is not a playable Ogg Opus stream".into());
        }
        let total_frames = out_stereo.len() / 2;
        let duration_ms = (total_frames as u64 * 1000) / OPUS_SAMPLE_RATE as u64;
        Ok(DecodedOpus {
            sample_rate: OPUS_SAMPLE_RATE,
            channels: 2,
            samples: out_stereo,
            duration_ms,
        })
    }

    pub fn is_opus_extension(path: &Path) -> bool {
        path.extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "ogg" | "oga" | "opus"))
    }
}
