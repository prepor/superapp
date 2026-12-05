//! Shared Rust RSS Reader engine for Superapp v2 (macOS desktop + Android Galaxy Fold 8).
//!
//! Owns unified `superapp.db` RSS schema + FTS5 + `SyncTx` E2EE replication of `rss_feeds` and
//! `rss_seen`, bounded RSS 2.0 / RDF / Atom 1.0 / JSON Feed parsing, website feed auto-discovery,
//! OPML path-or-XML import, and a single sequential SSRF-safe `RefreshWorker`.

pub mod db;
pub mod discover;
pub mod engine;
pub mod opml;
pub mod parse;

pub use db::{DEFAULT_ARTICLES_FILTER, PaginatedArticlePage, RSS_APP_MIGRATION_VERSION, RssDb};
pub use discover::{DiscoveredFeed, discover_feeds_from_html};
pub use engine::{
    REFRESH_INTERVAL_MS, RssEngine, RssEngineConfig, RssEvent, execute_agent_action_standalone,
};
pub use opml::{MAX_OPML_BYTES, OpmlDocument, OpmlSubscription, load_opml_input, parse_opml};
pub use parse::{
    MAX_FEED_BYTES, ParsedArticle, ParsedFeed, article_id_for, canonical_feed_url, feed_id_for_url,
    initial_title, normalize_user_input_url, parse_feed, render_article_doc,
};
