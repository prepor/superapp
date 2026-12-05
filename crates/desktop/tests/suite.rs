//! Unified Layer 3 GPUI desktop integration test suite (`VisualTestContext`).
//!
//! Single integration binary for fast linking, covering:
//! - `scroll_matrix`: compile-time exhaustive scroll coverage across all `PanelState` & `OverlayMode`
//!   variants with real macOS CoreText layout geometry and `DesktopTestProbe` row bounds.
//! - `mail_e2e_desktop`: full-stack `SuperappShell` + `MailEngine` + `MockJmapServer` + `MockMediaServer`
//!   verifying sync UI, 650ms virtual-clock dwell auto-read, non-collapse, real GPUI painted image
//!   sprites (`painted_image_sprites()`), semantic `ImageViewState`, and deep lazy thread loading.

#[path = "suite/agent_e2e_desktop.rs"]
mod agent_e2e_desktop;
#[path = "suite/calendar_e2e_desktop.rs"]
mod calendar_e2e_desktop;
#[path = "suite/custom_panel_e2e_desktop.rs"]
mod custom_panel_e2e_desktop;
#[path = "suite/files_e2e_desktop.rs"]
mod files_e2e_desktop;
#[path = "suite/mail_e2e_desktop.rs"]
mod mail_e2e_desktop;
#[path = "suite/notes_e2e_desktop.rs"]
mod notes_e2e_desktop;
#[path = "suite/rss_e2e_desktop.rs"]
mod rss_e2e_desktop;
#[path = "suite/scroll_matrix.rs"]
mod scroll_matrix;
#[path = "suite/terminal_e2e_desktop.rs"]
mod terminal_e2e_desktop;
#[path = "suite/workspace_persistence_e2e_desktop.rs"]
mod workspace_persistence_e2e_desktop;
