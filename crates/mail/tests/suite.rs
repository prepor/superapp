//! Unified Layer 2 integration test suite for `superapp-mail` against strict local mock servers
//! (`MockJmapServer`, `MockGmailServer`, `MockMediaServer`).
//!
//! Single integration test binary for fast link times; organized into submodules by domain.

#[path = "suite/gmail_sync.rs"]
mod gmail_sync;
#[path = "suite/jmap_sync.rs"]
mod jmap_sync;
#[path = "suite/media_and_cid.rs"]
mod media_and_cid;
