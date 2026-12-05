//! Shared pure-Rust Omamail-based HTML -> `RichDoc` engine and SSRF-safe
//! public-HTTP remote image proxy / cache consumed by both Mail and RSS.

pub mod html;
pub mod images;
pub mod media_proxy;

#[cfg(feature = "test-harness")]
pub use images::MediaHostOverrides;
