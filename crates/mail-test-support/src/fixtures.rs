//! Real encoded raster fixtures (PNG, JPEG, GIF, WebP, 1x1 tracker, >4096px tall PNG)
//! and helper builders so image decode, caching, and GPUI paint tests run against genuine bytes.

use std::io::Cursor;

use base64::Engine as _;
use image::{ImageFormat, Rgba, RgbaImage};

fn solid_rgba(width: u32, height: u32, color: [u8; 4]) -> RgbaImage {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let accent = if (x + y) % 16 < 8 { 0 } else { 18 };
        *px = Rgba([
            color[0].saturating_sub(accent),
            color[1].saturating_sub(accent),
            color[2].saturating_sub(accent),
            color[3],
        ]);
    }
    img
}

pub fn encode_png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let img = solid_rgba(width, height, color);
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .expect("encode png fixture");
    out.into_inner()
}

pub fn encode_jpeg(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
    let mut img = image::RgbImage::new(width, height);
    for px in img.pixels_mut() {
        *px = image::Rgb(color);
    }
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Jpeg)
        .expect("encode jpeg fixture");
    out.into_inner()
}

pub fn encode_gif(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let img = solid_rgba(width, height, color);
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Gif)
        .expect("encode gif fixture");
    out.into_inner()
}

pub fn encode_webp(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let img = solid_rgba(width, height, color);
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::WebP)
        .expect("encode webp fixture");
    out.into_inner()
}

pub fn png_1x1_tracker() -> Vec<u8> {
    encode_png(1, 1, [255, 255, 255, 0])
}

pub fn png_data_uri(width: u32, height: u32, color: [u8; 4]) -> String {
    let bytes = encode_png(width, height, color);
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!("data:image/png;base64,{b64}")
}

/// Generates a rich HTML newsletter covering all image paths:
/// hero `<img>`, table-cell `<img>`, `cid:` inline image, `data:image/png` inline raster,
/// 1x1 tracker without HTML width/height attributes, 404 broken image, and 302 redirect.
pub fn rich_media_newsletter_html(media_base: &str, cid_id: &str) -> String {
    let data_uri = png_data_uri(40, 40, [26, 86, 219, 255]);
    format!(
        r#"<html><body>
            <h1>Weekly Engineering Digest</h1>
            <p>Hero announcement below:</p>
            <p><img src="{media_base}/hero.png" alt="Hero Banner" width="240" height="120" /></p>
            <table>
              <tr><th>Preview</th><th>Summary</th></tr>
              <tr>
                <td><img src="{media_base}/cell.jpg" alt="Table Cell Photo" width="80" height="60" /></td>
                <td>Inline table cell image must resolve cleanly.</td>
              </tr>
              <tr>
                <td><img src="{media_base}/redirect-hero.png" alt="Redirected Badge" width="80" height="40" /></td>
                <td>302 public redirect must resolve cleanly.</td>
              </tr>
            </table>
            <p>Inline CID logo: <img src="cid:{cid_id}" alt="CID Logo" width="48" height="48" /></p>
            <p>Inline data raster: <img src="{data_uri}" alt="Data Raster" width="40" height="40" /></p>
            <p>Missing asset: <img src="{media_base}/missing.png" alt="Missing Chart" /></p>
            <img src="{media_base}/tiny-1x1.png" alt="" />
        </body></html>"#
    )
}
