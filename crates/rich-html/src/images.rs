//! SSRF-safe public-HTTP remote image proxy, raster validator, off-thread downscaler,
//! tracking-pixel filter, and disk LRU cache.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use image::ImageFormat;
use image::imageops::FilterType;
use reqwest::Client;
use url::Url;

use crate::html::{is_public_ip, is_public_url, url_hash};

pub const MAX_IMAGE_BYTES: usize = 12 * 1024 * 1024;
pub const MAX_IMAGE_SIDE: u32 = 1600;
pub const MAX_IMAGE_PIXELS: u64 = 4_000_000;
pub const MAX_REDIRECTS: usize = 3;
pub const IMAGE_CACHE_MAX_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageFetchOutcome {
    Ready {
        hash: String,
        local_path: PathBuf,
        width: u16,
        height: u16,
        size_bytes: u64,
    },
    BlockedTracker {
        hash: String,
    },
    Failed {
        hash: String,
        reason: String,
    },
}

/// Sniffs raster image format strictly from magic bytes (PNG, JPEG, GIF, WebP, BMP only — never SVG).
pub fn sniff_raster_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(ImageFormat::WebP)
    } else if bytes.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else {
        None
    }
}

#[cfg(feature = "test-harness")]
#[derive(Clone, Debug, Default)]
pub struct MediaHostOverrides {
    /// Exact `(scheme, lowercase_host, port)` -> local mock `SocketAddr` map (test-harness ONLY!).
    pub map: std::collections::HashMap<(String, String, u16), SocketAddr>,
}

/// Validates a URL and resolves DNS, ensuring EVERY returned IP is publicly routable (SSRF defense).
pub async fn resolve_public_target(raw_url: &str) -> Result<(Url, String, Vec<SocketAddr>), String> {
    resolve_public_target_inner(
        raw_url,
        #[cfg(feature = "test-harness")]
        None,
    )
    .await
}

/// Validates a URL and resolves DNS with optional dev/test host overrides (test-harness only).
#[cfg(feature = "test-harness")]
pub async fn resolve_public_target_with_overrides(
    raw_url: &str,
    overrides: Option<&MediaHostOverrides>,
) -> Result<(Url, String, Vec<SocketAddr>), String> {
    resolve_public_target_inner(raw_url, overrides).await
}

async fn resolve_public_target_inner(
    raw_url: &str,
    #[cfg(feature = "test-harness")] overrides: Option<&MediaHostOverrides>,
) -> Result<(Url, String, Vec<SocketAddr>), String> {
    if !is_public_url(raw_url) {
        return Err("non-public image URL rejected".into());
    }
    let parsed = Url::parse(raw_url).map_err(|e| format!("invalid url: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("unsupported scheme".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("userinfo in image URL rejected".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "missing host".to_string())?
        .to_string();
    let port = parsed.port_or_known_default().unwrap_or(443);

    #[cfg(feature = "test-harness")]
    if let Some(ov) = overrides {
        if let Some(addr) = ov
            .map
            .get(&(parsed.scheme().to_string(), host.to_ascii_lowercase(), port))
        {
            return Ok((parsed, host, vec![*addr]));
        }
        return Err(format!(
            "unmapped media host '{host}:{port}' blocked in test-harness"
        ));
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|e| format!("dns error: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err("dns returned no addresses".into());
    }
    if addrs.iter().any(|sa| !is_public_ip(sa.ip())) {
        return Err("resolved private/loopback IP rejected".into());
    }
    Ok((parsed, host, addrs))
}

/// Synchronous DNS + public-IP SSRF guard for callers on non-Tokio worker pools (e.g. GPUI
/// background executor or Android JNI before handing a media URL to `AVPlayer` / `MediaPlayer`).
pub fn resolve_public_target_blocking(raw_url: &str) -> Result<(Url, String, Vec<SocketAddr>), String> {
    use std::net::ToSocketAddrs;

    if !is_public_url(raw_url) {
        return Err("non-public media URL rejected".into());
    }
    let parsed = Url::parse(raw_url).map_err(|e| format!("invalid url: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("unsupported scheme".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("userinfo in media URL rejected".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "missing host".to_string())?
        .to_string();
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addrs: Vec<SocketAddr> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("dns error: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err("dns returned no addresses".into());
    }
    if addrs.iter().any(|sa| !is_public_ip(sa.ip())) {
        return Err("resolved private/loopback IP rejected".into());
    }
    Ok((parsed, host, addrs))
}

/// Fetches a remote image through DNS-pinned public HTTP (re-checking redirects),
/// validates magic bytes, drops <= 2x2 tracking pixels, downscales oversized images off-thread,
/// and persists into `cache_dir/<hash>.png`.
pub async fn fetch_and_cache_image(raw_url: &str, cache_dir: &Path) -> ImageFetchOutcome {
    fetch_and_cache_image_inner(
        raw_url,
        cache_dir,
        #[cfg(feature = "test-harness")]
        None,
    )
    .await
}

#[cfg(feature = "test-harness")]
pub async fn fetch_and_cache_image_with_overrides(
    raw_url: &str,
    cache_dir: &Path,
    overrides: Option<&MediaHostOverrides>,
) -> ImageFetchOutcome {
    fetch_and_cache_image_inner(raw_url, cache_dir, overrides).await
}

async fn fetch_and_cache_image_inner(
    raw_url: &str,
    cache_dir: &Path,
    #[cfg(feature = "test-harness")] overrides: Option<&MediaHostOverrides>,
) -> ImageFetchOutcome {
    let hash = url_hash(raw_url);
    let mut current_url = raw_url.to_string();

    for hop in 0..=MAX_REDIRECTS {
        let (parsed, host, addrs) = match resolve_public_target_inner(
            &current_url,
            #[cfg(feature = "test-harness")]
            overrides,
        )
        .await
        {
            Ok(v) => v,
            Err(reason) => return ImageFetchOutcome::Failed { hash, reason },
        };

        let client = match Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(6))
            .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) SuperappMail/2.0")
            .resolve_to_addrs(&host, &addrs)
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                return ImageFetchOutcome::Failed {
                    hash,
                    reason: format!("client build failed: {e}"),
                };
            }
        };

        let resp = match client
            .get(parsed.clone())
            .header(
                reqwest::header::ACCEPT,
                "image/png,image/jpeg,image/webp,image/gif,image/bmp,*/*;q=0.5",
            )
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return ImageFetchOutcome::Failed {
                    hash,
                    reason: format!("http fetch failed: {e}"),
                };
            }
        };

        if resp.status().is_redirection() {
            if hop == MAX_REDIRECTS {
                return ImageFetchOutcome::Failed {
                    hash,
                    reason: "too many redirects".into(),
                };
            }
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return ImageFetchOutcome::Failed {
                    hash,
                    reason: "redirect missing Location".into(),
                };
            };
            match parsed.join(loc) {
                Ok(next) => {
                    current_url = next.to_string();
                    continue;
                }
                Err(e) => {
                    return ImageFetchOutcome::Failed {
                        hash,
                        reason: format!("bad redirect url: {e}"),
                    };
                }
            }
        }

        if !resp.status().is_success() {
            return ImageFetchOutcome::Failed {
                hash,
                reason: format!("http {}", resp.status().as_u16()),
            };
        }

        if let Some(len) = resp.content_length()
            && len as usize > MAX_IMAGE_BYTES
        {
            return ImageFetchOutcome::Failed {
                hash,
                reason: "image exceeds 12 MiB cap".into(),
            };
        }

        let mut bytes = Vec::new();
        let mut resp = resp;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if bytes.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                        return ImageFetchOutcome::Failed {
                            hash,
                            reason: "image stream exceeds 12 MiB cap".into(),
                        };
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => {
                    return ImageFetchOutcome::Failed {
                        hash,
                        reason: format!("image stream interrupted: {e}"),
                    };
                }
            }
        }

        let out_dir = cache_dir.to_path_buf();
        let hash_clone = hash.clone();
        return tokio::task::spawn_blocking(move || {
            process_and_save_raster(&hash_clone, &bytes, &out_dir)
        })
        .await
        .unwrap_or_else(|e| ImageFetchOutcome::Failed {
            hash,
            reason: format!("image decode join error: {e}"),
        });
    }

    ImageFetchOutcome::Failed {
        hash,
        reason: "redirect loop".into(),
    }
}

/// Validates raster bytes, drops <= 2x2 tracking pixels, downscales oversized images, and saves to disk.
pub fn process_and_save_raster(
    hash: &str,
    bytes: &[u8],
    cache_dir: &Path,
) -> ImageFetchOutcome {
    let Some(format) = sniff_raster_format(bytes) else {
        return ImageFetchOutcome::Failed {
            hash: hash.to_string(),
            reason: "unsupported or non-raster image bytes".into(),
        };
    };

    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let Ok(decoded) = reader.decode() else {
        return ImageFetchOutcome::Failed {
            hash: hash.to_string(),
            reason: "raster decode failed or exceeds safe dimensions".into(),
        };
    };

    let (w, h) = (decoded.width(), decoded.height());
    if w <= 2 && h <= 2 {
        return ImageFetchOutcome::BlockedTracker {
            hash: hash.to_string(),
        };
    }

    let needs_downscale =
        w > MAX_IMAGE_SIDE || h > MAX_IMAGE_SIDE || (w as u64) * (h as u64) > MAX_IMAGE_PIXELS;

    if let Err(e) = std::fs::create_dir_all(cache_dir) {
        return ImageFetchOutcome::Failed {
            hash: hash.to_string(),
            reason: format!("mkdir cache failed: {e}"),
        };
    }

    if !needs_downscale && matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        let ext = if format == ImageFormat::Png { "png" } else { "jpg" };
        let path = cache_dir.join(format!("{hash}.{ext}"));
        if let Err(e) = std::fs::write(&path, bytes) {
            return ImageFetchOutcome::Failed {
                hash: hash.to_string(),
                reason: format!("write failed: {e}"),
            };
        }
        return ImageFetchOutcome::Ready {
            hash: hash.to_string(),
            local_path: path,
            width: w.min(u16::MAX as u32) as u16,
            height: h.min(u16::MAX as u32) as u16,
            size_bytes: bytes.len() as u64,
        };
    }

    // Downscale cleanly (or normalize GIF/WebP/BMP into fast-loading PNG for GPUI + Compose).
    let resized = if needs_downscale {
        let mut scale = (MAX_IMAGE_SIDE as f64 / w.max(h) as f64).min(1.0);
        let px_scale = (MAX_IMAGE_PIXELS as f64 / ((w as f64) * (h as f64))).sqrt();
        scale = scale.min(px_scale);
        let nw = ((w as f64 * scale).round() as u32).max(1);
        let nh = ((h as f64 * scale).round() as u32).max(1);
        decoded.resize_exact(nw, nh, FilterType::Triangle)
    } else {
        decoded
    };
    let (fw, fh) = (resized.width(), resized.height());
    let path = cache_dir.join(format!("{hash}.png"));
    if let Err(e) = resized.save_with_format(&path, ImageFormat::Png) {
        return ImageFetchOutcome::Failed {
            hash: hash.to_string(),
            reason: format!("save png failed: {e}"),
        };
    }
    let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    ImageFetchOutcome::Ready {
        hash: hash.to_string(),
        local_path: path,
        width: fw.min(u16::MAX as u32) as u16,
        height: fh.min(u16::MAX as u32) as u16,
        size_bytes,
    }
}

/// Decodes an inline `data:image/...;base64,...` raster URI and caches it safely on disk.
pub fn cache_data_raster_uri(hash: &str, data_uri: &str, cache_dir: &Path) -> ImageFetchOutcome {
    let Some((_, payload)) = data_uri.split_once(',') else {
        return ImageFetchOutcome::Failed {
            hash: hash.to_string(),
            reason: "malformed data uri".into(),
        };
    };
    let clean: String = payload
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if clean.len() > MAX_IMAGE_BYTES * 2 {
        return ImageFetchOutcome::Failed {
            hash: hash.to_string(),
            reason: "inline data image exceeds cap".into(),
        };
    }
    let Ok(bytes) = STANDARD.decode(clean.as_bytes()) else {
        return ImageFetchOutcome::Failed {
            hash: hash.to_string(),
            reason: "invalid base64 image data".into(),
        };
    };
    process_and_save_raster(hash, &bytes, cache_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn process_raster_blocks_1x1_tracker_and_rejects_svg() {
        let dir = std::env::temp_dir().join("superapp-mail-img-test");
        let _ = std::fs::remove_dir_all(&dir);

        // SVG must be rejected by magic-byte sniff.
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>";
        assert!(matches!(
            process_and_save_raster("svg1", svg, &dir),
            ImageFetchOutcome::Failed { .. }
        ));

        // 1x1 PNG must be classified as BlockedTracker.
        let tiny: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::new(1, 1);
        let mut tiny_bytes = std::io::Cursor::new(Vec::new());
        tiny.write_to(&mut tiny_bytes, ImageFormat::Png).unwrap();
        assert!(matches!(
            process_and_save_raster("trk1", tiny_bytes.get_ref(), &dir),
            ImageFetchOutcome::BlockedTracker { .. }
        ));

        // Normal 64x48 PNG succeeds and writes to cache dir.
        let ok_img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::new(64, 48);
        let mut ok_bytes = std::io::Cursor::new(Vec::new());
        ok_img.write_to(&mut ok_bytes, ImageFormat::Png).unwrap();
        match process_and_save_raster("ok1", ok_bytes.get_ref(), &dir) {
            ImageFetchOutcome::Ready {
                width,
                height,
                local_path,
                ..
            } => {
                assert_eq!((width, height), (64, 48));
                assert!(local_path.exists());
            }
            other => panic!("expected Ready, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
