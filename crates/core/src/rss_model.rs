//! Pure platform-agnostic RSS domain models shared across `superapp-core`,
//! `superapp-rss`, Desktop GPUI, and Android JNI.

use std::collections::BTreeMap;

use crate::ui::RichDoc;

/// Canonical filter key normalization for per-panel RSS query isolation.
pub fn normalize_rss_filter_key(filter: &str) -> String {
    filter.trim().to_string()
}

/// Summary row for one subscribed feed in `rss.feeds`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RssFeedSummary {
    /// Deterministic 32-char lowercase hex ID (`sha256(canonical_url)[..32]`).
    pub id: String,
    pub url: String,
    /// Display title (`fetched_title` > `rss_feeds.title` > host).
    pub title: String,
    pub unseen_count: u64,
    pub checked_ms: Option<i64>,
    pub error: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub refreshing: bool,
}

/// Summary row for one article in `rss.articles`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RssArticleSummary {
    /// Deterministic 64-char lowercase hex ID (`sha256(feed_url || '\0' || guid)`).
    pub id: String,
    pub feed_id: String,
    pub feed_title: String,
    pub title: String,
    pub url: String,
    pub author: String,
    pub published_ms: i64,
    /// Local-timezone calendar date (`YYYY-MM-DD`) computed by the SQLite engine in the same
    /// local timezone as `@date` SQL spans so near-midnight articles match identically client-side.
    #[cfg_attr(feature = "serde", serde(default))]
    pub local_date: String,
    pub snippet: String,
    pub seen: bool,
}

/// Full hydrated article rendered in `rss.article`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RssArticleDetail {
    pub id: String,
    pub feed_id: String,
    pub feed_title: String,
    pub title: String,
    pub url: String,
    pub author: String,
    pub published_ms: i64,
    pub seen: bool,
    pub reader_doc: RichDoc,
    #[cfg_attr(feature = "serde", serde(default))]
    pub original_doc: Option<RichDoc>,
    pub has_body: bool,
}

/// One alternate feed link discovered from a website HTML page during `rss.add_feed`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RssDiscoveredFeed {
    pub title: String,
    pub url: String,
    /// `"Atom"`, `"RSS"`, or `"JSON"`.
    pub format: String,
}

/// Result summary of an OPML import batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RssImportResult {
    pub added: usize,
    pub existing: usize,
    pub skipped: usize,
    /// Exact feed IDs newly subscribed or re-subscribed by this batch (used for 10s Undo alert).
    pub added_feed_ids: Vec<String>,
}

impl RssImportResult {
    pub fn summary(&self) -> String {
        let noun = if self.added == 1 { "feed" } else { "feeds" };
        format!(
            "{} {noun} imported · {} already subscribed · {} skipped",
            self.added, self.existing, self.skipped
        )
    }
}

/// Snapshot hydrated from `RssEngine` into `ShellState` whenever feeds, articles, or filters update.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RssHydration {
    pub feeds: Vec<RssFeedSummary>,
    pub articles: Vec<RssArticleSummary>,
    /// Per-filter server-evaluated article slices so multiple simultaneously open `rss.articles`
    /// panels (e.g. root `@unseen` alongside `@unseen @feed_id:X`) stay strictly isolated!
    #[cfg_attr(feature = "serde", serde(default))]
    pub articles_by_filter: BTreeMap<String, Vec<RssArticleSummary>>,
    pub total_unseen: u64,
    /// Filter string that produced `articles`.
    pub active_filter: String,
    /// Persisted root reading queue filter (`rss_local_prefs['articles_filter']`).
    pub persisted_filter: String,
    pub refreshing: bool,
    pub authors: Vec<String>,
    pub db_rev: u64,
}

impl RssHydration {
    /// Returns the authoritative article rows for `filter`, isolating simultaneous `rss.articles`
    /// panels in live mode while falling back to `self.articles` in demo mode.
    pub fn articles_for_filter(&self, filter: &str, live_mode: bool) -> &[RssArticleSummary] {
        let key = normalize_rss_filter_key(filter);
        if let Some(slice) = self.articles_by_filter.get(&key) {
            return slice.as_slice();
        }
        if !live_mode || normalize_rss_filter_key(&self.active_filter) == key {
            return &self.articles;
        }
        &[]
    }

    /// Finds any hydrated summary matching `article_id` across `articles` and `articles_by_filter`.
    pub fn find_article(&self, article_id: &str) -> Option<&RssArticleSummary> {
        self.articles
            .iter()
            .find(|a| a.id == article_id)
            .or_else(|| {
                self.articles_by_filter
                    .values()
                    .find_map(|list| list.iter().find(|a| a.id == article_id))
            })
    }
}
