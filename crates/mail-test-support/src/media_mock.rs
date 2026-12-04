//! Mock remote image/media HTTP server paired with `MediaHostOverrides`.
//!
//! Fixtures use public-shaped `http://cdn.fixture-mail.example.com/...` URLs so production
//! `html/policy.rs::is_public_url` and SSRF policies run 100% unmodified while `reqwest`
//! resolves `cdn.fixture-mail.example.com:80` strictly to this local loopback mock.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use superapp_mail::MediaHostOverrides;

use crate::fixtures::{encode_gif, encode_jpeg, encode_png, encode_webp, png_1x1_tracker};
use crate::http_server::{HttpRequest, HttpResponse, MockHttpServer};

pub const MEDIA_FIXTURE_HOST: &str = "cdn.fixture-mail.example.com";

#[derive(Default)]
struct MediaInner {
    custom_routes: HashMap<String, (String, Vec<u8>)>,
    requests: Vec<String>,
    flaky_attempts: usize,
}

pub struct MockMediaServer {
    server: MockHttpServer,
    inner: Arc<Mutex<MediaInner>>,
}

impl MockMediaServer {
    pub fn start() -> Self {
        let inner = Arc::new(Mutex::new(MediaInner::default()));
        let inner_srv = Arc::clone(&inner);

        let hero_png = encode_png(240, 120, [30, 30, 30, 255]);
        let cell_jpg = encode_jpeg(80, 60, [217, 56, 30]);
        let anim_gif = encode_gif(64, 64, [26, 86, 219, 255]);
        let badge_webp = encode_webp(96, 48, [60, 60, 60, 255]);
        let tracker_png = png_1x1_tracker();
        let tall_png = encode_png(64, 5000, [40, 40, 40, 255]);
        let flaky_png = encode_png(120, 80, [16, 120, 60, 255]);

        let server = MockHttpServer::start(move |req: HttpRequest| {
            let mut g = inner_srv.lock().unwrap();
            g.requests.push(req.path.clone());
            if let Some((ct, bytes)) = g.custom_routes.get(&req.path).cloned() {
                return HttpResponse::bytes(200, &ct, bytes);
            }
            match req.path.as_str() {
                "/hero.png" => HttpResponse::bytes(200, "image/png", hero_png.clone()),
                "/cell.jpg" => HttpResponse::bytes(200, "image/jpeg", cell_jpg.clone()),
                "/anim.gif" => HttpResponse::bytes(200, "image/gif", anim_gif.clone()),
                "/badge.webp" => HttpResponse::bytes(200, "image/webp", badge_webp.clone()),
                "/tracker-1x1.png" | "/tiny-1x1.png" => {
                    HttpResponse::bytes(200, "image/png", tracker_png.clone())
                }
                "/tall-5000.png" => HttpResponse::bytes(200, "image/png", tall_png.clone()),
                "/missing.png" => HttpResponse::text(404, "not found"),
                "/fake-html.png" => {
                    HttpResponse::bytes(200, "text/html", b"<html>not an image</html>".to_vec())
                }
                "/redirect-hero.png" => {
                    HttpResponse::redirect(302, &format!("http://{MEDIA_FIXTURE_HOST}/hero.png"))
                }
                "/redirect-loopback.png" => {
                    HttpResponse::redirect(302, "http://127.0.0.1:9/secret.png")
                }
                "/flaky-once.png" => {
                    g.flaky_attempts += 1;
                    if g.flaky_attempts == 1 {
                        HttpResponse::text(500, "transient failure")
                    } else {
                        HttpResponse::bytes(200, "image/png", flaky_png.clone())
                    }
                }
                other if other.starts_with("/batch-") && other.ends_with(".png") => {
                    let n: u8 = other
                        .trim_start_matches("/batch-")
                        .trim_end_matches(".png")
                        .parse::<u32>()
                        .map(|v| (v % 200) as u8)
                        .unwrap_or(10);
                    let png = encode_png(24, 24, [30 + n, 50, 220u8.saturating_sub(n), 255]);
                    HttpResponse::bytes(200, "image/png", png)
                }
                _ => HttpResponse::text(404, "unknown media route"),
            }
        });

        Self { server, inner }
    }

    pub fn addr(&self) -> SocketAddr {
        self.server.addr()
    }

    /// Public-shaped fixture base URL (`http://cdn.fixture-mail.example.com`) that passes
    /// production `html/policy.rs::is_public_url` unmodified and routes via `host_overrides()`.
    pub fn fixture_base_url(&self) -> String {
        format!("http://{MEDIA_FIXTURE_HOST}")
    }

    pub fn host_overrides(&self) -> MediaHostOverrides {
        let mut overrides = MediaHostOverrides::default();
        overrides.map.insert(
            ("http".to_string(), MEDIA_FIXTURE_HOST.to_string(), 80),
            self.server.addr(),
        );
        overrides
    }

    pub fn register_bytes(&self, path: impl Into<String>, content_type: impl Into<String>, bytes: Vec<u8>) {
        self.inner
            .lock()
            .unwrap()
            .custom_routes
            .insert(path.into(), (content_type.into(), bytes));
    }

    pub fn requests(&self) -> Vec<String> {
        self.inner.lock().unwrap().requests.clone()
    }

    pub fn clear_requests(&self) {
        self.inner.lock().unwrap().requests.clear();
    }
}
