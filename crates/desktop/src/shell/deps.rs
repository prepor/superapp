//! Dependency-injection seams for `SuperappShell`.
//!
//! In production, `ShellDeps::production(...)` uses live macOS Keychain + `MailEngine` +
//! native OS hooks + smooth 120Hz springs. Under tests (`ShellDeps::for_test(...)` /
//! `MailRuntimeMode::Injected` / `Disabled`), tests run in complete isolation from real
//! user mailboxes, Keychain, dialogs, browser opens, and live hardware modifier state.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use superapp_agents::AgentEngine;
use superapp_calendar::CalendarEngine;
use superapp_core::{RestoredHostState, ShellState};
use superapp_custom_panels::CustomPanelEngine;
use superapp_files::FilesEngine;
use superapp_mail::MailEngine;
use superapp_notes::{NotesEngine, NotesEvent};
use superapp_rss::RssEngine;
use superapp_sync::{SyncEngine, SyncEvent};

use crate::macos;

/// Controls whether shell springs animate smoothly across frames or snap immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimMode {
    Smooth,
    Instant,
}

/// How `SuperappShell` acquires its `MailEngine` runtime.
pub enum MailRuntimeMode {
    /// Start the real user `MailEngine` against `MailEngineConfig::macos_default()` & Keychain.
    Production,
    /// Use a caller-constructed `MailEngine` (e.g. temp dir + `MemoryCredentialStore` + mocks).
    Injected {
        engine: Arc<MailEngine>,
        wake_rx: Option<smol::channel::Receiver<()>>,
        poll_interval: Option<Duration>,
    },
    /// Do not start or attach any `MailEngine` (pure UI / scroll tests).
    Disabled,
}

/// How `SuperappShell` acquires its `CalendarEngine` runtime.
pub enum CalendarRuntimeMode {
    /// Start the real user `CalendarEngine` sharing `MailEngine`'s Google token manager.
    Production,
    /// Use a caller-constructed `CalendarEngine` (temp dir + mock Google Calendar v3 server).
    Injected {
        engine: Arc<CalendarEngine>,
        wake_rx: Option<smol::channel::Receiver<()>>,
    },
    /// Do not start or attach any `CalendarEngine` (pure UI / scroll / mail-only tests).
    Disabled,
}

/// How `SuperappShell` acquires its `RssEngine` runtime.
pub enum RssRuntimeMode {
    /// Start the real user `RssEngine` against unified `superapp.db`.
    Production,
    /// Use a caller-constructed `RssEngine` (temp dir + mock HTTP feed server).
    Injected {
        engine: Arc<RssEngine>,
        wake_rx: Option<smol::channel::Receiver<()>>,
    },
    /// Do not start or attach any `RssEngine` (pure UI / bench / non-RSS tests).
    Disabled,
}

/// How `SuperappShell` acquires its `AgentEngine` runtime.
pub enum AgentRuntimeMode {
    /// Start the real user `AgentEngine` against unified `superapp.db` & macOS Keychain.
    Production,
    /// Use a caller-constructed `AgentEngine` (e.g. temp dir + mock Anthropic SSE server).
    Injected {
        engine: Arc<AgentEngine>,
        wake_rx: Option<smol::channel::Receiver<()>>,
    },
    /// Do not start or attach any `AgentEngine` (pure UI / scroll / mail-only tests).
    Disabled,
}

/// How `SuperappShell` acquires its `CustomPanelEngine` QuickJS runtime.
pub enum CustomPanelRuntimeMode {
    /// Start the real user `CustomPanelEngine` against unified `superapp.db` (macOS exec enabled).
    Production,
    /// Use a caller-constructed `CustomPanelEngine` (temp dir + deterministic tests).
    Injected {
        engine: Arc<CustomPanelEngine>,
        wake_rx: Option<smol::channel::Receiver<()>>,
    },
    /// Do not start or attach any `CustomPanelEngine` (pure UI / bench / scroll tests).
    Disabled,
}

/// How `SuperappShell` acquires its `NotesEngine` runtime.
pub enum NotesRuntimeMode {
    /// Start the real user `NotesEngine` against unified `superapp.db`.
    Production,
    /// Use a caller-constructed `NotesEngine` (e.g. temp dir + deterministic tests).
    Injected {
        engine: Arc<NotesEngine>,
        event_rx: smol::channel::Receiver<NotesEvent>,
    },
    /// Do not start or attach any `NotesEngine` (pure UI / scroll / mail-only tests).
    Disabled,
}

/// How `SuperappShell` acquires its `SyncEngine` runtime.
pub enum SyncRuntimeMode {
    /// Start the real user `SyncEngine` against unified `superapp.db` & macOS Keychain.
    Production,
    /// Use a caller-constructed `SyncEngine` (e.g. temp dir + `InMemoryTransport`).
    Injected {
        engine: Arc<SyncEngine>,
        event_rx: smol::channel::Receiver<SyncEvent>,
    },
    /// Do not start or attach any `SyncEngine` (pure UI / scroll / mail-only tests).
    Disabled,
}

/// How `SuperappShell` acquires its local macOS `TerminalManager` runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalRuntimeMode {
    /// Spawn real user login shells in local PTYs (`EngineMode::Real`).
    Production,
    /// Deterministic in-process demo shells (`EngineMode::Demo`; never spawns user's shell).
    Demo,
    /// No terminal engine attached.
    Disabled,
}

/// How `SuperappShell` acquires its `FilesEngine` runtime.
pub enum FilesRuntimeMode {
    /// Start the real user `FilesEngine` against the real OS filesystem (`RealDisk`) & watcher.
    Production,
    /// Use a caller-constructed `FilesEngine` (e.g. deterministic `MemDisk` or temp dir).
    Injected {
        engine: Arc<FilesEngine>,
        wake_rx: Option<smol::channel::Receiver<()>>,
    },
    /// Do not start or attach any `FilesEngine` (static demo fallback / bench / scroll tests).
    Disabled,
}

/// Platform OS side-effect boundary (every `crate::macos::*` call used by `SuperappShell`).
pub trait OsHooks: Send + Sync + 'static {
    fn open_url(&self, url: &str);
    fn open_file(&self, path: &Path);
    fn open_attachment_safely(&self, path: &Path);
    fn pick_attachment_dialog(&self) -> Option<PathBuf>;
    fn drain_pending_mailto_urls(&self) -> Vec<String>;
    fn is_control_key_currently_pressed(&self) -> Option<bool>;
    fn copy_sensitive_local_only(&self, text: &str) -> Result<Vec<u8>, String>;
    fn clear_clipboard_if_sha256_matches(&self, expected_sha256: &[u8]);
}

/// Default live macOS platform implementation.
pub struct ProductionOsHooks;

impl OsHooks for ProductionOsHooks {
    fn open_url(&self, url: &str) {
        macos::open_url_in_os(url);
    }

    fn open_file(&self, path: &Path) {
        macos::open_file_in_os(path);
    }

    fn open_attachment_safely(&self, path: &Path) {
        macos::open_attachment_safely(path);
    }

    fn pick_attachment_dialog(&self) -> Option<PathBuf> {
        macos::pick_attachment_dialog()
    }

    fn drain_pending_mailto_urls(&self) -> Vec<String> {
        macos::drain_pending_mailto_urls()
    }

    fn is_control_key_currently_pressed(&self) -> Option<bool> {
        macos::is_control_key_currently_pressed()
    }

    fn copy_sensitive_local_only(&self, text: &str) -> Result<Vec<u8>, String> {
        macos::copy_sensitive_local_only(text)
    }

    fn clear_clipboard_if_sha256_matches(&self, expected_sha256: &[u8]) {
        macos::clear_clipboard_if_sha256_matches(expected_sha256);
    }
}

/// Recording mock OS hooks for deterministic desktop tests (zero dialogs, zero browser launches).
#[cfg(feature = "test-harness")]
#[derive(Default)]
pub struct RecordingOsHooks {
    pub opened_urls: std::sync::Mutex<Vec<String>>,
    pub opened_files: std::sync::Mutex<Vec<String>>,
    pub opened_attachments: std::sync::Mutex<Vec<String>>,
    pub pending_mailto: std::sync::Mutex<Vec<String>>,
    pub picked_attachment: std::sync::Mutex<Option<PathBuf>>,
    pub control_pressed: std::sync::atomic::AtomicBool,
    pub sensitive_copy_digests: std::sync::Mutex<Vec<Vec<u8>>>,
    pub sensitive_cleared_digests: std::sync::Mutex<Vec<Vec<u8>>>,
}

#[cfg(feature = "test-harness")]
impl RecordingOsHooks {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

#[cfg(feature = "test-harness")]
impl OsHooks for RecordingOsHooks {
    fn open_url(&self, url: &str) {
        if let Ok(mut g) = self.opened_urls.lock() {
            g.push(url.to_string());
        }
    }

    fn open_file(&self, path: &Path) {
        if let Ok(mut g) = self.opened_files.lock() {
            g.push(path.to_string_lossy().into_owned());
        }
    }

    fn open_attachment_safely(&self, path: &Path) {
        if let Ok(mut g) = self.opened_attachments.lock() {
            g.push(path.to_string_lossy().into_owned());
        }
    }

    fn pick_attachment_dialog(&self) -> Option<PathBuf> {
        self.picked_attachment
            .lock()
            .ok()
            .and_then(|mut g| g.take())
    }

    fn drain_pending_mailto_urls(&self) -> Vec<String> {
        self.pending_mailto
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    fn is_control_key_currently_pressed(&self) -> Option<bool> {
        Some(self.control_pressed.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn copy_sensitive_local_only(&self, text: &str) -> Result<Vec<u8>, String> {
        let digest = superapp_storage::sync_meta::sha256_bytes(text.as_bytes()).to_vec();
        if let Ok(mut g) = self.sensitive_copy_digests.lock() {
            g.push(digest.clone());
        }
        Ok(digest)
    }

    fn clear_clipboard_if_sha256_matches(&self, expected_sha256: &[u8]) {
        if let Ok(mut g) = self.sensitive_cleared_digests.lock() {
            g.push(expected_sha256.to_vec());
        }
    }
}

/// Complete dependency bundle injected into `SuperappShell::new_with_deps`.
pub struct ShellDeps {
    pub initial_state: ShellState,
    pub restored_host: RestoredHostState,
    pub workspace_state_db: Option<PathBuf>,
    #[cfg(feature = "test-harness")]
    pub test_expected_live_engines: Option<superapp_core::LiveEnginesExpected>,
    pub mail_mode: MailRuntimeMode,
    pub notes_mode: NotesRuntimeMode,
    pub calendar_mode: CalendarRuntimeMode,
    pub rss_mode: RssRuntimeMode,
    pub agent_mode: AgentRuntimeMode,
    pub custom_panel_mode: CustomPanelRuntimeMode,
    pub sync_mode: SyncRuntimeMode,
    pub terminal_mode: TerminalRuntimeMode,
    pub files_mode: FilesRuntimeMode,
    pub os_hooks: Arc<dyn OsHooks>,
    pub anim_mode: AnimMode,
    pub bench_overview: bool,
    pub bench_sidebar: bool,
    pub perf_log: bool,
}

impl ShellDeps {
    pub fn production(bench_overview: bool, bench_sidebar: bool, perf_log: bool) -> Self {
        let (initial_state, restored_host, workspace_state_db) = if bench_overview || bench_sidebar
        {
            let mut demo = ShellState::demo();
            if bench_overview {
                // Include a live Demo Terminal panel in Overview zoom benchmarks.
                demo.launch_into_sidebar(
                    superapp_core::PanelKey::new("terminal.session", "new"),
                    false,
                );
            }
            (demo, RestoredHostState::default(), None)
        } else {
            let data_dir = superapp_storage::default_macos_data_dir();
            match superapp_storage::ensure_unified_db(&data_dir) {
                Ok(db_path) => match superapp_storage::load_workspace_snapshot(&db_path) {
                    Ok(Some(snap)) => {
                        let (state, host) = ShellState::from_workspace_snapshot(snap, true, false);
                        (state, host, Some(db_path))
                    }
                    Ok(None) => (
                        ShellState::fresh_start(true, false),
                        RestoredHostState::default(),
                        Some(db_path),
                    ),
                    Err(err) => {
                        eprintln!(
                            "[superapp-desktop] failed to load workspace_state (disabling saves for this session): {err}"
                        );
                        (
                            ShellState::fresh_start(true, false),
                            RestoredHostState::default(),
                            None,
                        )
                    }
                },
                Err(err) => {
                    eprintln!(
                        "[superapp-desktop] failed to open superapp.db for workspace restore (disabling saves for this session): {err}"
                    );
                    (
                        ShellState::fresh_start(true, false),
                        RestoredHostState::default(),
                        None,
                    )
                }
            }
        };
        Self {
            initial_state,
            restored_host,
            workspace_state_db,
            #[cfg(feature = "test-harness")]
            test_expected_live_engines: None,
            mail_mode: if bench_overview || bench_sidebar {
                MailRuntimeMode::Disabled
            } else {
                MailRuntimeMode::Production
            },
            notes_mode: if bench_overview || bench_sidebar {
                NotesRuntimeMode::Disabled
            } else {
                NotesRuntimeMode::Production
            },
            calendar_mode: if bench_overview || bench_sidebar {
                CalendarRuntimeMode::Disabled
            } else {
                CalendarRuntimeMode::Production
            },
            rss_mode: if bench_overview || bench_sidebar {
                RssRuntimeMode::Disabled
            } else {
                RssRuntimeMode::Production
            },
            agent_mode: if bench_overview || bench_sidebar {
                AgentRuntimeMode::Disabled
            } else {
                AgentRuntimeMode::Production
            },
            custom_panel_mode: if bench_overview || bench_sidebar {
                CustomPanelRuntimeMode::Disabled
            } else {
                CustomPanelRuntimeMode::Production
            },
            sync_mode: if bench_overview || bench_sidebar {
                SyncRuntimeMode::Disabled
            } else {
                SyncRuntimeMode::Production
            },
            terminal_mode: if bench_overview || bench_sidebar {
                TerminalRuntimeMode::Demo
            } else {
                TerminalRuntimeMode::Production
            },
            files_mode: if bench_overview || bench_sidebar {
                FilesRuntimeMode::Disabled
            } else {
                FilesRuntimeMode::Production
            },
            os_hooks: Arc::new(ProductionOsHooks),
            anim_mode: AnimMode::Smooth,
            bench_overview,
            bench_sidebar,
            perf_log,
        }
    }

    #[cfg(feature = "test-harness")]
    pub fn for_test(initial_state: ShellState, mail_mode: MailRuntimeMode) -> Self {
        Self {
            initial_state,
            restored_host: RestoredHostState::default(),
            workspace_state_db: None,
            #[cfg(feature = "test-harness")]
            test_expected_live_engines: None,
            mail_mode,
            notes_mode: NotesRuntimeMode::Disabled,
            calendar_mode: CalendarRuntimeMode::Disabled,
            rss_mode: RssRuntimeMode::Disabled,
            agent_mode: AgentRuntimeMode::Disabled,
            custom_panel_mode: CustomPanelRuntimeMode::Disabled,
            sync_mode: SyncRuntimeMode::Disabled,
            terminal_mode: TerminalRuntimeMode::Demo,
            files_mode: FilesRuntimeMode::Disabled,
            os_hooks: RecordingOsHooks::new(),
            anim_mode: AnimMode::Instant,
            bench_overview: false,
            bench_sidebar: false,
            perf_log: false,
        }
    }

    #[cfg(feature = "test-harness")]
    pub fn with_notes_mode(mut self, notes_mode: NotesRuntimeMode) -> Self {
        self.notes_mode = notes_mode;
        self
    }

    #[cfg(feature = "test-harness")]
    pub fn with_calendar_mode(mut self, calendar_mode: CalendarRuntimeMode) -> Self {
        self.calendar_mode = calendar_mode;
        self
    }

    #[cfg(feature = "test-harness")]
    pub fn with_rss_mode(mut self, rss_mode: RssRuntimeMode) -> Self {
        self.rss_mode = rss_mode;
        self
    }

    #[cfg(feature = "test-harness")]
    pub fn with_agent_mode(mut self, agent_mode: AgentRuntimeMode) -> Self {
        self.agent_mode = agent_mode;
        self
    }

    #[cfg(feature = "test-harness")]
    pub fn with_custom_panel_mode(mut self, custom_panel_mode: CustomPanelRuntimeMode) -> Self {
        self.custom_panel_mode = custom_panel_mode;
        self
    }

    #[cfg(feature = "test-harness")]
    pub fn with_sync_mode(mut self, sync_mode: SyncRuntimeMode) -> Self {
        self.sync_mode = sync_mode;
        self
    }

    #[cfg(feature = "test-harness")]
    pub fn with_terminal_mode(mut self, terminal_mode: TerminalRuntimeMode) -> Self {
        self.terminal_mode = terminal_mode;
        self
    }

    #[cfg(feature = "test-harness")]
    pub fn with_files_mode(mut self, files_mode: FilesRuntimeMode) -> Self {
        self.files_mode = files_mode;
        self
    }

    #[cfg(feature = "test-harness")]
    pub fn with_workspace_state_db(mut self, db_path: PathBuf) -> Self {
        self.workspace_state_db = Some(db_path);
        self
    }

    #[cfg(feature = "test-harness")]
    pub fn with_test_expected_live_engines(
        mut self,
        expected: superapp_core::LiveEnginesExpected,
    ) -> Self {
        self.test_expected_live_engines = Some(expected);
        self
    }

    #[cfg(feature = "test-harness")]
    pub fn with_restored_host(mut self, restored_host: RestoredHostState) -> Self {
        self.restored_host = restored_host;
        self
    }
}
