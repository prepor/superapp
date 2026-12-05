//! Shared Rust Agents runtime for Superapp v2 (macOS desktop + Android Galaxy Fold 8).
//!
//! Built on unified `superapp.db` (`superapp-storage`), Anthropic Messages API SSE streaming
//! (Claude Opus 5.5 default, Sonnet 5.5, Haiku 5.5), Anthropic native `defer_loading` +
//! `tool_search_tool_regex` with automatic 4-tool fallback, read-only SQLite + declarative
//! schema tools, native PDF/image mail attachment reading, and inline Allow/Refuse approvals.

pub mod anthropic;
pub mod attachments;
pub mod credentials;
pub mod custom_panel_tools;
pub mod db;
pub mod engine;
pub mod prompt;

pub use credentials::{
    AgentCredentialStore, CallbackAgentCredentialStore, MemoryAgentCredentialStore,
    VaultAgentCredentialStore,
};
#[cfg(target_os = "macos")]
pub use credentials::MacAgentKeychainStore;
pub use db::{AgentDb, migrate_agents_schema_at_startup};
pub use engine::{
    AgentEngine, AgentEngineConfig, AgentEvent, PanelAiRunRequest, TerminalExecPollResponse,
    TerminalExecRequest, TerminalExecResponse, TerminalExecStartResponse, TerminalInspectResponse,
    TerminalReadBridge, TerminalReadRequest, TerminalReadResponse,
};
pub use prompt::{ToolWireMode, build_anthropic_tools, build_system_prompt, freeze_context_pill};
