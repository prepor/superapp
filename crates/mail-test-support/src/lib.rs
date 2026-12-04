//! Shared dev-only mock HTTP servers and deterministic mail/media fixtures for Superapp v2.
//!
//! Every mock server runs on its OWN dedicated OS thread + single-thread Tokio runtime so
//! synchronous `#[test]` / `#[gpui::test]` suites can call blocking `MailEngine::wait_idle`
//! and drop `MailEngine` cleanly without deadlocking or panicking inside a Tokio context.

pub mod fixtures;
pub mod gmail_mock;
pub mod http_server;
pub mod jmap_mock;
pub mod media_mock;

pub use gmail_mock::{MockGmailMessage, MockGmailServer, MockGmailThread};
pub use http_server::{HttpRequest, HttpResponse, MockHttpServer};
pub use jmap_mock::{
    MockJmapAttachment, MockJmapEmail, MockJmapServer, RequestBarrier, validate_jmap_email_property,
};
pub use media_mock::{MEDIA_FIXTURE_HOST, MockMediaServer};
