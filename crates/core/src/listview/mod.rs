//! Universal reusable `ListView` brick engine.
//!
//! Powers every collection in Superapp v2: Mail, Files, Contacts, Notes,
//! Backlinks, Roadmap, Checklists (`checked: Option<bool>`), SQL Tables,
//! SQL Query Rows (`columns` + `cells`), Agent Sessions, and Effects.
//!
//! Capabilities:
//! - Free-text + structured `@tag` / `@tag:value` / `@not:tag` filtering
//! - Live `@` autocomplete & non-destructive error diagnostics
//! - Stable-key cursor with post-mutation retained-row support
//! - Keyboard-complete multi-selection (`Space`, `Shift+↑/↓`, `Cmd+A`, `Esc`)
//! - Hidden-marked-rows band (marked items hidden by active filter stay selected)
//! - Directional cursor advance past archived/removed rows

mod autocomplete;
mod model;
mod query;
mod state;

pub use model::{
    AutocompleteItem, FilterTagDef, ListRow, ListViewModel, ProjectedRow, TagKind,
    sanitize_single_line,
};
pub(crate) use query::{FilterTerm, parse_filter};
pub use query::filter_mentions_tag;
pub use state::ListState;
