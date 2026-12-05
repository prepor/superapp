//! Unified `superapp.db` persistence, `SyncTx` mutations, FTS5 full-text search,
//! date filter parsing, and `DOC_VERSION` lazy rebuild for RSS.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::Value;
use superapp_core::rss_model::{
    RssArticleDetail, RssArticleSummary, RssFeedSummary, RssHydration, RssImportResult,
    normalize_rss_filter_key,
};
use superapp_core::ui::{DocBlock, DocMode, InlineSpan, RichDoc};
use superapp_rich_html::html::{DOC_VERSION, ImageResolver};
use superapp_storage::{
    StorageError, StorageResult, SyncTx, app_migration_version, init_sync_schema, open_in_memory,
    open_sync_rw, set_app_migration_version,
};

use crate::opml::OpmlSubscription;
use crate::parse::{
    ParsedFeed, article_id_for, doc_to_plain_text, feed_id_for_url, make_snippet,
    render_article_doc,
};

pub const RSS_APP_MIGRATION_VERSION: i64 = 2;
/// Bumps independently on top of `rich-html::DOC_VERSION` whenever RSS's rendering mode changes
/// (e.g. defaulting every article to `DocMode::Original`), while still cascading automatically on
/// any future `rich-html::DOC_VERSION` bump.
pub const RSS_DOC_VERSION: u32 = DOC_VERSION + 1;
pub const DEFAULT_ARTICLES_FILTER: &str = "@unseen";
pub const DEFAULT_ARTICLES_LIMIT: usize = 500;
const SYNC_CHUNK_SIZE: usize = 100;
const MAX_FEED_TITLE_BYTES: usize = 512;
const MAX_FEED_URL_BYTES: usize = 4096;
pub const AGENT_READ_PAGE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct DueFeedRow {
    pub feed_id: String,
    pub url: String,
    pub etag: String,
    pub last_modified: String,
    pub checked_ms: Option<i64>,
    pub requested_seq: i64,
    pub completed_seq: i64,
}

#[derive(Clone, Debug)]
pub struct PaginatedArticlePage {
    pub article_id: String,
    pub feed_id: String,
    pub feed_title: String,
    pub title: String,
    pub author: String,
    pub url: String,
    pub published_ms: i64,
    pub seen: bool,
    pub body_text: String,
    pub offset: usize,
    pub total_bytes: usize,
    pub next_offset: Option<usize>,
}

pub struct RssDb {
    conn: Connection,
}

impl RssDb {
    pub fn open(db_path: &Path) -> StorageResult<Self> {
        let conn = open_sync_rw(db_path)?;
        let mut db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    pub fn open_in_memory() -> StorageResult<Self> {
        let conn = open_in_memory()?;
        let mut db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn migrate(&mut self) -> StorageResult<()> {
        init_sync_schema(&self.conn, "Superapp", "local")?;
        let ver = app_migration_version(&self.conn, "rss")?;
        if ver < 1 {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS rss_feeds (
                    id TEXT PRIMARY KEY NOT NULL,
                    url TEXT NOT NULL DEFAULT '' UNIQUE,
                    title TEXT NOT NULL DEFAULT '',
                    subscribed INTEGER NOT NULL DEFAULT 1,
                    created_ms INTEGER NOT NULL DEFAULT 0,
                    updated_ms INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_rss_feeds_subscribed
                    ON rss_feeds(subscribed, title COLLATE NOCASE, id);

                CREATE TABLE IF NOT EXISTS rss_feed_state (
                    feed_id TEXT PRIMARY KEY NOT NULL REFERENCES rss_feeds(id),
                    fetched_title TEXT NOT NULL DEFAULT '',
                    checked_ms INTEGER,
                    error TEXT NOT NULL DEFAULT '',
                    etag TEXT NOT NULL DEFAULT '',
                    last_modified TEXT NOT NULL DEFAULT '',
                    requested_seq INTEGER NOT NULL DEFAULT 0,
                    completed_seq INTEGER NOT NULL DEFAULT -1
                );

                CREATE TABLE IF NOT EXISTS rss_articles (
                    id TEXT PRIMARY KEY NOT NULL,
                    feed_id TEXT NOT NULL REFERENCES rss_feeds(id),
                    guid TEXT NOT NULL,
                    title TEXT NOT NULL DEFAULT '',
                    url TEXT NOT NULL DEFAULT '',
                    author TEXT NOT NULL DEFAULT '',
                    published_ms INTEGER NOT NULL,
                    fetched_ms INTEGER NOT NULL,
                    snippet TEXT NOT NULL DEFAULT '',
                    body_text TEXT NOT NULL DEFAULT '',
                    raw_content TEXT,
                    content_type TEXT NOT NULL DEFAULT 'text/html',
                    base_url TEXT NOT NULL DEFAULT '',
                    reader_doc_json TEXT NOT NULL DEFAULT '',
                    original_doc_json TEXT,
                    doc_version INTEGER NOT NULL DEFAULT 0,
                    seen INTEGER NOT NULL DEFAULT 0,
                    UNIQUE(feed_id, guid)
                );
                CREATE INDEX IF NOT EXISTS idx_rss_articles_queue
                    ON rss_articles(seen, published_ms ASC, id ASC);
                CREATE INDEX IF NOT EXISTS idx_rss_articles_order
                    ON rss_articles(published_ms ASC, id ASC);
                CREATE INDEX IF NOT EXISTS idx_rss_articles_feed
                    ON rss_articles(feed_id, seen, published_ms ASC, id ASC);

                CREATE TABLE IF NOT EXISTS rss_seen (
                    id TEXT PRIMARY KEY NOT NULL,
                    feed_id TEXT NOT NULL DEFAULT '',
                    feed_url TEXT NOT NULL DEFAULT '',
                    guid TEXT NOT NULL DEFAULT '',
                    seen INTEGER NOT NULL DEFAULT 0,
                    updated_ms INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_rss_seen_feed
                    ON rss_seen(feed_id, seen);

                CREATE VIRTUAL TABLE IF NOT EXISTS rss_articles_fts USING fts5(
                    title,
                    author,
                    feed_title,
                    body_text,
                    tokenize = 'unicode61 remove_diacritics 2'
                );

                CREATE TABLE IF NOT EXISTS rss_articles_fts_map (
                    article_id TEXT PRIMARY KEY NOT NULL,
                    fts_rowid INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS rss_local_prefs (
                    key TEXT PRIMARY KEY NOT NULL,
                    value TEXT NOT NULL
                );",
            )?;
            set_app_migration_version(&self.conn, "rss", 1)?;
        }
        if ver < 2 {
            // Invalidate pre-v6 cached RichDoc JSON so no incompatible blobs remain on disk;
            // `load_article_detail` lazily rebuilds each opened article from `raw_content`.
            self.conn.execute_batch("SAVEPOINT rss_mig_v2;")?;
            let mig_res = (|| -> StorageResult<()> {
                self.conn.execute(
                    "UPDATE rss_articles
                     SET reader_doc_json = '', original_doc_json = NULL
                     WHERE doc_version < ?1
                       AND (reader_doc_json != '' OR original_doc_json IS NOT NULL)",
                    params![RSS_DOC_VERSION as i64],
                )?;
                set_app_migration_version(&self.conn, "rss", RSS_APP_MIGRATION_VERSION)?;
                Ok(())
            })();
            match mig_res {
                Ok(()) => self.conn.execute_batch("RELEASE SAVEPOINT rss_mig_v2;")?,
                Err(err) => {
                    let _ = self.conn.execute_batch(
                        "ROLLBACK TO SAVEPOINT rss_mig_v2; RELEASE SAVEPOINT rss_mig_v2;",
                    );
                    return Err(err);
                }
            }
        } else if ver < RSS_APP_MIGRATION_VERSION {
            set_app_migration_version(&self.conn, "rss", RSS_APP_MIGRATION_VERSION)?;
        }
        Ok(())
    }

    pub fn get_persisted_filter(&self) -> StorageResult<String> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM rss_local_prefs WHERE key = 'articles_filter'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val.unwrap_or_else(|| DEFAULT_ARTICLES_FILTER.to_string()))
    }

    pub fn set_persisted_filter(&self, filter: &str) -> StorageResult<()> {
        self.conn.execute(
            "INSERT INTO rss_local_prefs (key, value) VALUES ('articles_filter', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![filter],
        )?;
        Ok(())
    }

    /// Returns `true` if `canonical_url` is currently actively subscribed (`subscribed = 1`).
    pub fn is_actively_subscribed(&self, canonical_url: &str) -> StorageResult<bool> {
        let feed_id = feed_id_for_url(canonical_url);
        let active: Option<i64> = self
            .conn
            .query_row(
                "SELECT subscribed FROM rss_feeds WHERE id = ?1",
                params![&feed_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(active == Some(1))
    }

    /// Subscribes (or re-subscribes) to `canonical_url` via `SyncTx`, optionally ingesting an
    /// already-fetched [`ParsedFeed`] immediately so Add Feed avoids a duplicate network round-trip.
    #[allow(clippy::too_many_arguments)]
    pub fn subscribe_feed(
        &self,
        canonical_url: &str,
        title_hint: &str,
        initial_feed: Option<(&ParsedFeed, &str, &str)>,
        now_ms: i64,
    ) -> StorageResult<(String, bool, usize)> {
        let feed_id = feed_id_for_url(canonical_url);
        let initial_title = initial_feed
            .map(|(f, _, _)| f.title.as_str())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(title_hint)
            .trim()
            .to_string();

        let existing_sub: Option<(i64, String, i64)> = self
            .conn
            .query_row(
                "SELECT subscribed, title, created_ms FROM rss_feeds WHERE id = ?1",
                params![&feed_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        if matches!(existing_sub, Some((1, _, _))) {
            return Ok((feed_id, false, 0));
        }

        let created_ms = existing_sub
            .as_ref()
            .map(|(_, _, c)| if *c > 0 { *c } else { now_ms })
            .unwrap_or(now_ms);
        let stored_title = if !initial_title.is_empty() {
            initial_title.clone()
        } else {
            existing_sub
                .as_ref()
                .map(|(_, t, _)| t.clone())
                .unwrap_or_default()
        };

        let mut stx = SyncTx::begin(&self.conn, now_ms)?;
        stx.conn().execute(
            "INSERT INTO rss_feeds (id, url, title, subscribed, created_ms, updated_ms)
             VALUES (?1, ?2, ?3, 1, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
                 url = excluded.url,
                 title = CASE WHEN excluded.title <> '' THEN excluded.title ELSE rss_feeds.title END,
                 subscribed = 1,
                 created_ms = excluded.created_ms,
                 updated_ms = excluded.updated_ms",
            params![&feed_id, canonical_url, &stored_title, created_ms, now_ms],
        )?;
        stx.record_set_cols(
            "rss_feeds",
            &feed_id,
            vec![
                ("url", Value::String(canonical_url.to_string())),
                ("title", Value::String(stored_title.clone())),
                ("subscribed", Value::from(1i64)),
                ("created_ms", Value::from(created_ms)),
                ("updated_ms", Value::from(now_ms)),
            ],
            None,
        )?;
        stx.conn().execute(
            "INSERT INTO rss_feed_state (feed_id, fetched_title, requested_seq, completed_seq)
             VALUES (?1, ?2, 0, -1)
             ON CONFLICT(feed_id) DO UPDATE SET
                 requested_seq = requested_seq + 1,
                 error = ''",
            params![&feed_id, &stored_title],
        )?;
        stx.commit()?;

        let mut ingested = 0usize;
        if let Some((parsed, etag, last_modified)) = initial_feed {
            ingested = self.ingest_fetched_feed(
                &feed_id,
                canonical_url,
                parsed,
                etag,
                last_modified,
                now_ms,
                None,
            )?;
        }

        Ok((feed_id, true, ingested))
    }

    /// Sets `subscribed` (`true` = restore, `false` = soft-unsubscribe) for one or more feeds via `SyncTx`.
    pub fn set_feeds_subscribed(
        &self,
        feed_ids: &[String],
        subscribed: bool,
        now_ms: i64,
    ) -> StorageResult<Vec<String>> {
        let sub_int: i64 = if subscribed { 1 } else { 0 };
        let mut changed = Vec::new();
        for chunk in feed_ids.chunks(SYNC_CHUNK_SIZE) {
            let mut stx = SyncTx::begin(&self.conn, now_ms)?;
            for fid in chunk {
                let row: Option<(i64, String)> = stx
                    .conn()
                    .query_row(
                        "SELECT subscribed, url FROM rss_feeds WHERE id = ?1",
                        params![fid],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((prev, url)) = row else {
                    continue;
                };
                if prev == sub_int {
                    continue;
                }
                stx.conn().execute(
                    "UPDATE rss_feeds SET subscribed = ?1, updated_ms = ?2 WHERE id = ?3",
                    params![sub_int, now_ms, fid],
                )?;
                stx.record_set_cols(
                    "rss_feeds",
                    fid,
                    vec![
                        ("url", Value::String(url)),
                        ("subscribed", Value::from(sub_int)),
                        ("updated_ms", Value::from(now_ms)),
                    ],
                    None,
                )?;
                if subscribed {
                    stx.conn().execute(
                        "INSERT INTO rss_feed_state (feed_id, requested_seq, completed_seq)
                         VALUES (?1, 0, -1)
                         ON CONFLICT(feed_id) DO UPDATE SET requested_seq = requested_seq + 1",
                        params![fid],
                    )?;
                }
                changed.push(fid.clone());
            }
            stx.commit()?;
        }
        Ok(changed)
    }

    /// Imports deduplicated OPML subscriptions in chunks of `<= 200` feeds per `SyncTx`,
    /// preserving existing subscriptions, cached articles, and read marks.
    pub fn import_opml_subscriptions(
        &self,
        subs: &[OpmlSubscription],
        skipped: usize,
        now_ms: i64,
    ) -> StorageResult<RssImportResult> {
        let mut result = RssImportResult {
            added: 0,
            existing: 0,
            skipped,
            added_feed_ids: Vec::new(),
        };

        // Pre-validate & clamp EVERY prospective OPML subscription BEFORE starting the first
        // SyncTx chunk so an invalid/oversized tail entry can NEVER fail after earlier chunks committed!
        let mut validated: Vec<(String, String, String)> = Vec::with_capacity(subs.len());
        let mut seen_ids = HashSet::with_capacity(subs.len());
        for sub in subs {
            let trimmed_url = sub.url.trim();
            if trimmed_url.is_empty() || trimmed_url.len() > MAX_FEED_URL_BYTES {
                result.skipped += 1;
                continue;
            }
            let feed_id = feed_id_for_url(trimmed_url);
            if !seen_ids.insert(feed_id.clone()) {
                result.skipped += 1;
                continue;
            }
            let clean_title = clamp_utf8_bytes(sub.title.trim(), MAX_FEED_TITLE_BYTES);
            validated.push((feed_id, trimmed_url.to_string(), clean_title));
        }

        for chunk in validated.chunks(SYNC_CHUNK_SIZE) {
            let mut stx = SyncTx::begin(&self.conn, now_ms)?;
            for (feed_id, url, clean_title) in chunk {
                let prev: Option<(i64, String, i64)> = stx
                    .conn()
                    .query_row(
                        "SELECT subscribed, title, created_ms FROM rss_feeds WHERE id = ?1",
                        params![feed_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                if matches!(prev, Some((1, _, _))) {
                    result.existing += 1;
                    continue;
                }
                let created_ms = prev
                    .as_ref()
                    .map(|(_, _, c)| if *c > 0 { *c } else { now_ms })
                    .unwrap_or(now_ms);
                let title = prev
                    .as_ref()
                    .and_then(|(_, t, _)| (!t.trim().is_empty()).then(|| clamp_utf8_bytes(t.trim(), MAX_FEED_TITLE_BYTES)))
                    .unwrap_or_else(|| clean_title.clone());
                stx.conn().execute(
                    "INSERT INTO rss_feeds (id, url, title, subscribed, created_ms, updated_ms)
                     VALUES (?1, ?2, ?3, 1, ?4, ?5)
                     ON CONFLICT(id) DO UPDATE SET
                         url = excluded.url,
                         title = excluded.title,
                         subscribed = 1,
                         created_ms = excluded.created_ms,
                         updated_ms = excluded.updated_ms",
                    params![feed_id, url, &title, created_ms, now_ms],
                )?;
                stx.record_set_cols(
                    "rss_feeds",
                    feed_id,
                    vec![
                        ("url", Value::String(url.clone())),
                        ("title", Value::String(title)),
                        ("subscribed", Value::from(1i64)),
                        ("created_ms", Value::from(created_ms)),
                        ("updated_ms", Value::from(now_ms)),
                    ],
                    None,
                )?;
                stx.conn().execute(
                    "INSERT INTO rss_feed_state (feed_id, requested_seq, completed_seq)
                     VALUES (?1, 0, -1)
                     ON CONFLICT(feed_id) DO UPDATE SET requested_seq = requested_seq + 1",
                    params![feed_id],
                )?;
                result.added_feed_ids.push(feed_id.clone());
                result.added += 1;
            }
            stx.commit()?;
        }

        Ok(result)
    }

    /// Marks explicit article IDs seen (`true`) or unseen (`false`) via `SyncTx` into `rss_seen`
    /// and projects `rss_articles.seen` atomically.
    pub fn mark_articles_seen(
        &self,
        article_ids: &[String],
        seen: bool,
        now_ms: i64,
    ) -> StorageResult<usize> {
        let seen_int: i64 = if seen { 1 } else { 0 };
        let mut updated = 0usize;
        for chunk in article_ids.chunks(SYNC_CHUNK_SIZE) {
            let mut stx = SyncTx::begin(&self.conn, now_ms)?;
            for aid in chunk {
                let row: Option<(String, String, String, i64)> = stx
                    .conn()
                    .query_row(
                        "SELECT a.feed_id, f.url, a.guid, a.seen
                           FROM rss_articles a
                           JOIN rss_feeds f ON f.id = a.feed_id
                          WHERE a.id = ?1",
                        params![aid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?;
                let Some((feed_id, feed_url, guid, prev_seen)) = row else {
                    continue;
                };
                if prev_seen == seen_int {
                    continue;
                }
                stx.conn().execute(
                    "INSERT INTO rss_seen (id, feed_id, feed_url, guid, seen, updated_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(id) DO UPDATE SET
                         seen = excluded.seen,
                         updated_ms = excluded.updated_ms",
                    params![aid, &feed_id, &feed_url, &guid, seen_int, now_ms],
                )?;
                stx.conn().execute(
                    "UPDATE rss_articles SET seen = ?1 WHERE id = ?2",
                    params![seen_int, aid],
                )?;
                stx.record_set_cols(
                    "rss_seen",
                    aid,
                    vec![
                        ("feed_id", Value::String(feed_id)),
                        ("feed_url", Value::String(feed_url)),
                        ("guid", Value::String(guid)),
                        ("seen", Value::from(seen_int)),
                        ("updated_ms", Value::from(now_ms)),
                    ],
                    None,
                )?;
                updated += 1;
            }
            stx.commit()?;
        }
        Ok(updated)
    }

    /// Marks every cached article belonging to `feed_id` as seen or unseen via `SyncTx`.
    pub fn mark_feed_seen(&self, feed_id: &str, seen: bool, now_ms: i64) -> StorageResult<usize> {
        let want_prev: i64 = if seen { 0 } else { 1 };
        let ids: Vec<String> = {
            let mut stmt = self.conn.prepare(
                "SELECT id FROM rss_articles WHERE feed_id = ?1 AND seen = ?2 ORDER BY published_ms ASC, id ASC",
            )?;
            stmt.query_map(params![feed_id, want_prev], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        if ids.is_empty() {
            return Ok(0);
        }
        self.mark_articles_seen(&ids, seen, now_ms)
    }

    /// Increments `requested_seq` on `rss_feed_state` for specific feeds or all subscribed feeds.
    pub fn request_refresh(&self, feed_ids: Option<&[String]>) -> StorageResult<usize> {
        let tx = superapp_storage::sync_meta::begin_immediate_retry(&self.conn)?;
        tx.execute(
            "INSERT OR IGNORE INTO rss_feed_state (feed_id, requested_seq, completed_seq)
             SELECT id, 0, -1 FROM rss_feeds WHERE subscribed = 1",
            [],
        )?;
        let n = match feed_ids {
            Some(ids) if !ids.is_empty() => {
                let mut total = 0usize;
                for fid in ids {
                    total += tx.execute(
                        "UPDATE rss_feed_state
                            SET requested_seq = requested_seq + 1
                          WHERE feed_id = ?1
                            AND EXISTS (SELECT 1 FROM rss_feeds f WHERE f.id = ?1 AND f.subscribed = 1)",
                        params![fid],
                    )?;
                }
                total
            }
            _ => tx.execute(
                "UPDATE rss_feed_state
                    SET requested_seq = requested_seq + 1
                  WHERE EXISTS (SELECT 1 FROM rss_feeds f WHERE f.id = rss_feed_state.feed_id AND f.subscribed = 1)",
                [],
            )?,
        };
        tx.commit()?;
        Ok(n)
    }

    /// Selects the single highest-priority subscribed feed for the sequential `RefreshWorker`.
    pub fn next_due_feed(&self) -> StorageResult<Option<DueFeedRow>> {
        self.conn
            .query_row(
                "SELECT f.id, f.url,
                        COALESCE(s.etag, ''), COALESCE(s.last_modified, ''),
                        s.checked_ms,
                        COALESCE(s.requested_seq, 0), COALESCE(s.completed_seq, -1)
                   FROM rss_feeds f
                   LEFT JOIN rss_feed_state s ON s.feed_id = f.id
                  WHERE f.subscribed = 1
                  ORDER BY (COALESCE(s.requested_seq, 0) != COALESCE(s.completed_seq, -1)) DESC,
                           s.checked_ms ASC NULLS FIRST,
                           f.id ASC
                  LIMIT 1",
                [],
                |r| {
                    Ok(DueFeedRow {
                        feed_id: r.get(0)?,
                        url: r.get(1)?,
                        etag: r.get(2)?,
                        last_modified: r.get(3)?,
                        checked_ms: r.get(4)?,
                        requested_seq: r.get(5)?,
                        completed_seq: r.get(6)?,
                    })
                },
            )
            .optional()
            .map_err(StorageError::from)
    }

    /// Records a 304 Not Modified or fetch/parse error for a feed (discarded silently if unsubscribed).
    pub fn record_refresh_outcome(
        &self,
        feed_id: &str,
        checked_ms: i64,
        completed_seq: i64,
        error: &str,
    ) -> StorageResult<bool> {
        let tx = superapp_storage::sync_meta::begin_immediate_retry(&self.conn)?;
        let active: Option<i64> = tx
            .query_row(
                "SELECT subscribed FROM rss_feeds WHERE id = ?1",
                params![feed_id],
                |r| r.get(0),
            )
            .optional()?;
        if active != Some(1) {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO rss_feed_state (feed_id, checked_ms, error, requested_seq, completed_seq)
             VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT(feed_id) DO UPDATE SET
                 checked_ms = excluded.checked_ms,
                 error = excluded.error,
                 completed_seq = excluded.completed_seq",
            params![feed_id, checked_ms, error, completed_seq],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Atomically ingests a parsed feed response into `rss_feed_state`, `rss_articles`, and FTS5.
    /// Skips unchanged articles (avoiding write/FTS churn) and re-checks `subscribed = 1` inside
    /// the write transaction. Always renders `DocMode::Original` (matching Mail).
    #[allow(clippy::too_many_arguments)]
    pub fn ingest_fetched_feed(
        &self,
        feed_id: &str,
        canonical_feed_url: &str,
        feed: &ParsedFeed,
        etag: &str,
        last_modified: &str,
        now_ms: i64,
        completed_seq: Option<i64>,
    ) -> StorageResult<usize> {
        // Load existing article signatures read-only so completely unchanged articles skip HTML
        // re-rendering, UPDATEs, and FTS rewrites.
        #[allow(clippy::type_complexity)]
        let mut existing_sigs: HashMap<
            String,
            (String, String, String, String, String, String, i64),
        > = HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT id, title, url, author, COALESCE(raw_content, ''), content_type, base_url, doc_version
                   FROM rss_articles
                  WHERE feed_id = ?1",
            )?;
            let rows = stmt.query_map(params![feed_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, i64>(7)?,
                    ),
                ))
            })?;
            for row in rows {
                let (id, sig) = row?;
                existing_sigs.insert(id, sig);
            }
        }

        let resolver = ImageResolver::default();
        // Pre-render ONLY new or actually changed articles outside the SQLite write transaction!
        let mut prepared_rows = Vec::new();
        for a in &feed.articles {
            let aid = article_id_for(canonical_feed_url, &a.guid);
            if let Some((et, eu, ea, eraw, ect, ebase, ever)) = existing_sigs.get(&aid) {
                let raw_same =
                    *eraw == a.raw_content && *ect == a.content_type && *ebase == a.base_url;
                let meta_same = *et == a.title && *eu == a.url && *ea == a.author;
                if raw_same && meta_same && *ever >= RSS_DOC_VERSION as i64 {
                    continue;
                }
            }
            let rendered = render_article_doc(
                &a.raw_content,
                &a.content_type,
                &a.base_url,
                DocMode::Original,
                &resolver,
            );
            let plain = doc_to_plain_text(&rendered.doc);
            let snippet = make_snippet(&plain);
            let doc_json = serde_json::to_string(&rendered.doc).unwrap_or_default();
            prepared_rows.push((aid, a, plain, snippet, doc_json));
        }

        let tx = superapp_storage::sync_meta::begin_immediate_retry(&self.conn)?;
        let active: Option<i64> = tx
            .query_row(
                "SELECT subscribed FROM rss_feeds WHERE id = ?1",
                params![feed_id],
                |r| r.get(0),
            )
            .optional()?;
        if active != Some(1) {
            return Ok(0);
        }

        let prev_display_title: String = tx
            .query_row(
                "SELECT COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url)
                   FROM rss_feeds f
                   LEFT JOIN rss_feed_state s ON s.feed_id = f.id
                  WHERE f.id = ?1",
                params![feed_id],
                |r| r.get(0),
            )
            .unwrap_or_default();

        let cur_req: i64 = tx
            .query_row(
                "SELECT requested_seq FROM rss_feed_state WHERE feed_id = ?1",
                params![feed_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let done_seq = completed_seq.unwrap_or(cur_req);

        tx.execute(
            "INSERT INTO rss_feed_state (
                feed_id, fetched_title, checked_ms, error, etag, last_modified, requested_seq, completed_seq
             ) VALUES (?1, ?2, ?3, '', ?4, ?5, ?6, ?7)
             ON CONFLICT(feed_id) DO UPDATE SET
                 fetched_title = CASE WHEN excluded.fetched_title <> '' THEN excluded.fetched_title ELSE rss_feed_state.fetched_title END,
                 checked_ms = excluded.checked_ms,
                 error = '',
                 etag = excluded.etag,
                 last_modified = excluded.last_modified,
                 completed_seq = excluded.completed_seq",
            params![feed_id, &feed.title, now_ms, etag, last_modified, cur_req, done_seq],
        )?;

        let display_feed_title: String = tx
            .query_row(
                "SELECT COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url)
                   FROM rss_feeds f
                   LEFT JOIN rss_feed_state s ON s.feed_id = f.id
                  WHERE f.id = ?1",
                params![feed_id],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| feed.title.clone());

        let mut updated_ids = HashSet::with_capacity(prepared_rows.len());
        let mut count = 0usize;
        for (aid, a, plain, snippet, doc_json) in prepared_rows {
            let pre_seen: i64 = tx
                .query_row(
                    "SELECT seen FROM rss_seen WHERE id = ?1",
                    params![&aid],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let raw_opt: Option<&str> = if a.raw_content.is_empty() {
                None
            } else {
                Some(a.raw_content.as_str())
            };
            let published_ms = a.published_ms.unwrap_or(now_ms);
            tx.execute(
                "INSERT INTO rss_articles (
                    id, feed_id, guid, title, url, author, published_ms, fetched_ms,
                    snippet, body_text, raw_content, content_type, base_url,
                    reader_doc_json, original_doc_json, doc_version, seen
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, NULL, ?15, ?16)
                 ON CONFLICT(feed_id, guid) DO UPDATE SET
                     title = excluded.title,
                     url = excluded.url,
                     author = excluded.author,
                     snippet = excluded.snippet,
                     body_text = excluded.body_text,
                     raw_content = excluded.raw_content,
                     content_type = excluded.content_type,
                     base_url = excluded.base_url,
                     reader_doc_json = excluded.reader_doc_json,
                     original_doc_json = NULL,
                     doc_version = excluded.doc_version",
                params![
                    &aid,
                    feed_id,
                    &a.guid,
                    &a.title,
                    &a.url,
                    &a.author,
                    published_ms,
                    now_ms,
                    &snippet,
                    &plain,
                    raw_opt,
                    &a.content_type,
                    &a.base_url,
                    &doc_json,
                    RSS_DOC_VERSION as i64,
                    pre_seen,
                ],
            )?;
            upsert_article_fts(&tx, &aid, &a.title, &a.author, &display_feed_title, &plain)?;
            updated_ids.insert(aid);
            count += 1;
        }

        // If the feed's display title changed, refresh FTS `feed_title` on remaining cached articles.
        if !prev_display_title.is_empty() && prev_display_title != display_feed_title {
            let mut stmt = tx.prepare(
                "SELECT id, title, author, body_text FROM rss_articles WHERE feed_id = ?1",
            )?;
            let to_retag: Vec<(String, String, String, String)> = stmt
                .query_map(params![feed_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);
            for (aid, t, auth, body) in to_retag {
                if !updated_ids.contains(&aid) {
                    upsert_article_fts(&tx, &aid, &t, &auth, &display_feed_title, &body)?;
                }
            }
        }

        tx.commit()?;
        Ok(count)
    }

    /// Loads the subscribed feed list, primary + per-open-panel filtered article queues, authors, and totals.
    pub fn load_hydration(
        &self,
        filter_query: &str,
        open_filters: &[String],
        active_refresh_feed_id: Option<&str>,
        db_rev: u64,
    ) -> StorageResult<RssHydration> {
        let feeds = self.list_feeds(active_refresh_feed_id)?;
        let primary_key = normalize_rss_filter_key(filter_query);
        let articles = self.query_articles(&primary_key, DEFAULT_ARTICLES_LIMIT)?;
        let mut articles_by_filter = BTreeMap::new();
        articles_by_filter.insert(primary_key.clone(), articles.clone());
        for f in open_filters {
            let k = normalize_rss_filter_key(f);
            if let std::collections::btree_map::Entry::Vacant(e) = articles_by_filter.entry(k) {
                let rows = self.query_articles(e.key(), DEFAULT_ARTICLES_LIMIT)?;
                e.insert(rows);
            }
        }
        let total_unseen: u64 = feeds.iter().map(|f| f.unseen_count).sum();
        let persisted_filter = self.get_persisted_filter()?;
        let authors = self.list_authors()?;
        let refreshing = active_refresh_feed_id.is_some();

        Ok(RssHydration {
            feeds,
            articles,
            articles_by_filter,
            total_unseen,
            active_filter: primary_key,
            persisted_filter,
            refreshing,
            authors,
            db_rev,
        })
    }

    pub fn list_feeds(&self, active_refresh_feed_id: Option<&str>) -> StorageResult<Vec<RssFeedSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT f.id,
                    f.url,
                    COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url) AS display_title,
                    (SELECT COUNT(*) FROM rss_articles a WHERE a.feed_id = f.id AND a.seen = 0) AS unseen_count,
                    s.checked_ms,
                    COALESCE(s.error, '')
               FROM rss_feeds f
               LEFT JOIN rss_feed_state s ON s.feed_id = f.id
              WHERE f.subscribed = 1
              ORDER BY display_title COLLATE NOCASE ASC, f.id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let refreshing = active_refresh_feed_id.is_some_and(|aid| aid == id);
                Ok(RssFeedSummary {
                    id,
                    url: r.get(1)?,
                    title: r.get(2)?,
                    unseen_count: r.get::<_, i64>(3)?.max(0) as u64,
                    checked_ms: r.get(4)?,
                    error: r.get(5)?,
                    refreshing,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_authors(&self) -> StorageResult<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT a.author
               FROM rss_articles a
               JOIN rss_feeds f ON f.id = a.feed_id
              WHERE f.subscribed = 1 AND a.author <> ''
              ORDER BY a.author COLLATE NOCASE ASC
              LIMIT 200",
        )?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Executes the server-backed oldest-first article query (`@unseen`, `@seen`, `@feed:`,
    /// `@feed_id:`, `@author:`, `@date`, and FTS5 body/title/author/feed search).
    pub fn query_articles(&self, filter_query: &str, limit: usize) -> StorageResult<Vec<RssArticleSummary>> {
        let parsed = parse_rss_query(filter_query);
        let mut sql = String::from(
            "SELECT a.id, a.feed_id,
                    COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url) AS feed_title,
                    a.title, a.url, a.author, a.published_ms, a.snippet, a.seen
               FROM rss_articles a
               JOIN rss_feeds f ON f.id = a.feed_id
               LEFT JOIN rss_feed_state s ON s.feed_id = f.id",
        );
        let mut binds: Vec<rusqlite::types::Value> = Vec::new();
        let mut where_clauses: Vec<String> = vec!["f.subscribed = 1".to_string()];

        if !parsed.text_terms.is_empty() {
            let fts_expr = build_fts_query(&parsed.text_terms);
            if !fts_expr.is_empty() {
                sql.push_str(
                    " JOIN rss_articles_fts_map fm ON fm.article_id = a.id
                      JOIN rss_articles_fts fts ON fts.rowid = fm.fts_rowid",
                );
                where_clauses.push("rss_articles_fts MATCH ?".to_string());
                binds.push(rusqlite::types::Value::Text(fts_expr));
            }
        }

        for cond in parsed.conditions {
            match cond {
                RssQueryCond::Seen(expected) => {
                    where_clauses.push(if expected {
                        "a.seen = 1".to_string()
                    } else {
                        "a.seen = 0".to_string()
                    });
                }
                RssQueryCond::FeedTitle { needle, negated } => {
                    let pattern = format!("%{}%", escape_like(&needle.to_lowercase()));
                    if negated {
                        where_clauses.push(
                            "LOWER(COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url)) NOT LIKE ? ESCAPE '\\'"
                                .to_string(),
                        );
                    } else {
                        where_clauses.push(
                            "LOWER(COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url)) LIKE ? ESCAPE '\\'"
                                .to_string(),
                        );
                    }
                    binds.push(rusqlite::types::Value::Text(pattern));
                }
                RssQueryCond::FeedId { id, negated } => {
                    where_clauses.push(if negated {
                        "a.feed_id <> ?".to_string()
                    } else {
                        "a.feed_id = ?".to_string()
                    });
                    binds.push(rusqlite::types::Value::Text(id));
                }
                RssQueryCond::Author { needle, negated } => {
                    let pattern = format!("%{}%", escape_like(&needle.to_lowercase()));
                    where_clauses.push(if negated {
                        "LOWER(a.author) NOT LIKE ? ESCAPE '\\'".to_string()
                    } else {
                        "LOWER(a.author) LIKE ? ESCAPE '\\'".to_string()
                    });
                    binds.push(rusqlite::types::Value::Text(pattern));
                }
                RssQueryCond::DateRange {
                    start_ms,
                    end_ms,
                    negated,
                } => match (start_ms, end_ms, negated) {
                    (Some(lo), Some(hi), false) => {
                        where_clauses.push("(a.published_ms >= ? AND a.published_ms < ?)".to_string());
                        binds.push(rusqlite::types::Value::Integer(lo));
                        binds.push(rusqlite::types::Value::Integer(hi));
                    }
                    (Some(lo), Some(hi), true) => {
                        where_clauses.push("(a.published_ms < ? OR a.published_ms >= ?)".to_string());
                        binds.push(rusqlite::types::Value::Integer(lo));
                        binds.push(rusqlite::types::Value::Integer(hi));
                    }
                    (Some(lo), None, false) => {
                        where_clauses.push("a.published_ms >= ?".to_string());
                        binds.push(rusqlite::types::Value::Integer(lo));
                    }
                    (Some(lo), None, true) => {
                        where_clauses.push("a.published_ms < ?".to_string());
                        binds.push(rusqlite::types::Value::Integer(lo));
                    }
                    (None, Some(hi), false) => {
                        where_clauses.push("a.published_ms < ?".to_string());
                        binds.push(rusqlite::types::Value::Integer(hi));
                    }
                    (None, Some(hi), true) => {
                        where_clauses.push("a.published_ms >= ?".to_string());
                        binds.push(rusqlite::types::Value::Integer(hi));
                    }
                    (None, None, _) => {}
                },
            }
        }

        sql.push_str(" WHERE ");
        sql.push_str(&where_clauses.join(" AND "));
        sql.push_str(" ORDER BY a.published_ms ASC, a.id ASC LIMIT ?");
        binds.push(rusqlite::types::Value::Integer(limit.max(1) as i64));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(binds), |r| {
                let published_ms: i64 = r.get(6)?;
                Ok(RssArticleSummary {
                    id: r.get(0)?,
                    feed_id: r.get(1)?,
                    feed_title: r.get(2)?,
                    title: r.get(3)?,
                    url: r.get(4)?,
                    author: r.get(5)?,
                    published_ms,
                    local_date: format_local_iso_day(published_ms),
                    snippet: r.get(7)?,
                    seen: r.get::<_, i64>(8)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Loads one article for `rss.article` in `DocMode::Original` (matching Mail), rebuilding from
    /// `raw_content` whenever `doc_version < RSS_DOC_VERSION`, patching cached local image/poster
    /// paths, and returning any remote image/poster URLs needing prefetch.
    pub fn load_article_detail(
        &self,
        article_id: &str,
        images_dir: &Path,
        failed_image_hashes: &HashSet<String>,
    ) -> StorageResult<Option<(RssArticleDetail, Vec<String>)>> {
        self.load_article_detail_inner(article_id, images_dir, failed_image_hashes, 0)
    }

    fn load_article_detail_inner(
        &self,
        article_id: &str,
        images_dir: &Path,
        failed_image_hashes: &HashSet<String>,
        attempt: u8,
    ) -> StorageResult<Option<(RssArticleDetail, Vec<String>)>> {
        #[allow(clippy::type_complexity)]
        let row: Option<(
            String,
            String,
            String,
            String,
            String,
            String,
            i64,
            i64,
            Option<String>,
            String,
            String,
            String,
            i64,
        )> = self
            .conn
            .query_row(
                "SELECT a.id, a.feed_id,
                        COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url) AS feed_title,
                        a.title, a.url, a.author, a.published_ms, a.seen,
                        a.raw_content, a.content_type, a.base_url,
                        a.reader_doc_json, a.doc_version
                   FROM rss_articles a
                   JOIN rss_feeds f ON f.id = a.feed_id
                   LEFT JOIN rss_feed_state s ON s.feed_id = f.id
                  WHERE a.id = ?1 AND f.subscribed = 1",
                params![article_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                        r.get(11)?,
                        r.get(12)?,
                    ))
                },
            )
            .optional()?;

        let Some((
            id,
            feed_id,
            mut feed_title,
            mut title,
            url,
            mut author,
            published_ms,
            seen_int,
            raw_content,
            content_type,
            base_url,
            mut doc_json,
            doc_version,
        )) = row
        else {
            return Ok(None);
        };

        let raw_str = raw_content.as_deref().unwrap_or("");
        let has_body = !raw_str.trim().is_empty();
        let resolver = ImageResolver::default();

        // Automatically rebuild stale cached docs from `raw_content` on RSS_DOC_VERSION bump using
        // an atomic CAS guard so a concurrent RefreshWorker update is NEVER overwritten, and
        // re-read live FTS metadata (title/author/feed_title) INSIDE the same BEGIN IMMEDIATE tx!
        if doc_version < RSS_DOC_VERSION as i64 || (doc_json.is_empty() && has_body) {
            let rendered =
                render_article_doc(raw_str, &content_type, &base_url, DocMode::Original, &resolver);
            let plain = doc_to_plain_text(&rendered.doc);
            let snippet = make_snippet(&plain);
            let next_doc_json = serde_json::to_string(&rendered.doc).unwrap_or_default();
            #[cfg(test)]
            if attempt == 0 {
                run_test_rebuild_hook();
            }
            let tx = superapp_storage::sync_meta::begin_immediate_retry(&self.conn)?;
            let updated = tx.execute(
                "UPDATE rss_articles
                    SET reader_doc_json = ?1,
                        original_doc_json = NULL,
                        body_text = ?2,
                        snippet = ?3,
                        doc_version = ?4
                  WHERE id = ?5
                    AND COALESCE(raw_content, '') = ?6
                    AND content_type = ?7
                    AND base_url = ?8",
                params![
                    &next_doc_json,
                    &plain,
                    &snippet,
                    RSS_DOC_VERSION as i64,
                    &id,
                    raw_str,
                    &content_type,
                    &base_url,
                ],
            )?;
            if updated == 1 {
                // Re-read authoritative FTS metadata inside the write tx so a concurrent
                // metadata-only refresh (renamed title/author/feed) is NEVER overwritten!
                if let Ok((cur_title, cur_author, cur_feed_title)) = tx.query_row(
                    "SELECT a.title, a.author,
                            COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url)
                       FROM rss_articles a
                       JOIN rss_feeds f ON f.id = a.feed_id
                       LEFT JOIN rss_feed_state s ON s.feed_id = f.id
                      WHERE a.id = ?1",
                    params![&id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                ) {
                    title = cur_title;
                    author = cur_author;
                    feed_title = cur_feed_title;
                }
                upsert_article_fts(&tx, &id, &title, &author, &feed_title, &plain)?;
                tx.commit()?;
                doc_json = next_doc_json;
            } else {
                drop(tx);
                if attempt < 2 {
                    return self.load_article_detail_inner(
                        article_id,
                        images_dir,
                        failed_image_hashes,
                        attempt + 1,
                    );
                }
                doc_json = next_doc_json;
            }
        }

        let mut reader_doc: RichDoc = if doc_json.is_empty() {
            RichDoc {
                mode: DocMode::Original,
                fallback_note: None,
                blocks: Vec::new(),
            }
        } else {
            serde_json::from_str(&doc_json).unwrap_or_else(|_| RichDoc::plain_text(raw_str))
        };

        let mut remote_urls = Vec::new();
        patch_doc_images(
            &mut reader_doc.blocks,
            images_dir,
            failed_image_hashes,
            &mut remote_urls,
        );

        let detail = RssArticleDetail {
            id,
            feed_id,
            feed_title,
            title,
            url,
            author,
            published_ms,
            seen: seen_int != 0,
            has_body: has_body && !reader_doc.blocks.is_empty(),
            reader_doc,
            original_doc: None,
        };
        Ok(Some((detail, remote_urls)))
    }

    /// Paginated UTF-8 reader for the `rss.read_article` agent action (64 KiB/page).
    pub fn read_article_paginated(
        &self,
        article_id: &str,
        offset: usize,
    ) -> StorageResult<Option<PaginatedArticlePage>> {
        #[allow(clippy::type_complexity)]
        let row: Option<(String, String, String, String, String, String, i64, i64, String)> = self
            .conn
            .query_row(
                "SELECT a.id, a.feed_id,
                        COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url) AS feed_title,
                        a.title, a.author, a.url, a.published_ms, a.seen, a.body_text
                   FROM rss_articles a
                   JOIN rss_feeds f ON f.id = a.feed_id
                   LEFT JOIN rss_feed_state s ON s.feed_id = f.id
                  WHERE a.id = ?1",
                params![article_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, feed_id, feed_title, title, author, url, published_ms, seen_int, body_text)) =
            row
        else {
            return Ok(None);
        };
        let total_bytes = body_text.len();
        let mut start = offset.min(total_bytes);
        while start < total_bytes && !body_text.is_char_boundary(start) {
            start += 1;
        }
        let mut end = start.saturating_add(AGENT_READ_PAGE_BYTES).min(total_bytes);
        while end > start && !body_text.is_char_boundary(end) {
            end -= 1;
        }
        let next_offset = (end < total_bytes).then_some(end);
        Ok(Some(PaginatedArticlePage {
            article_id: id,
            feed_id,
            feed_title,
            title,
            author,
            url,
            published_ms,
            seen: seen_int != 0,
            body_text: body_text[start..end].to_string(),
            offset: start,
            total_bytes,
            next_offset,
        }))
    }
}

fn upsert_article_fts(
    tx: &Connection,
    article_id: &str,
    title: &str,
    author: &str,
    feed_title: &str,
    body_text: &str,
) -> rusqlite::Result<()> {
    let existing: Option<i64> = tx
        .query_row(
            "SELECT fts_rowid FROM rss_articles_fts_map WHERE article_id = ?1",
            params![article_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(rowid) = existing {
        tx.execute("DELETE FROM rss_articles_fts WHERE rowid = ?1", params![rowid])?;
        tx.execute(
            "INSERT INTO rss_articles_fts (rowid, title, author, feed_title, body_text)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![rowid, title, author, feed_title, body_text],
        )?;
    } else {
        tx.execute(
            "INSERT INTO rss_articles_fts (title, author, feed_title, body_text)
             VALUES (?1, ?2, ?3, ?4)",
            params![title, author, feed_title, body_text],
        )?;
        let rowid = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO rss_articles_fts_map (article_id, fts_rowid) VALUES (?1, ?2)",
            params![article_id, rowid],
        )?;
    }
    Ok(())
}

/// Scans `blocks` for remote images and video posters, populating `local_path` from disk cache
/// (`images_dir/<hash>.png`) or collecting uncached URLs for background fetch.
fn patch_doc_images(
    blocks: &mut [DocBlock],
    images_dir: &Path,
    failed_hashes: &HashSet<String>,
    missing_urls: &mut Vec<String>,
) {
    let mut seen_urls: HashMap<String, ()> = HashMap::new();
    for u in missing_urls.iter() {
        seen_urls.insert(u.clone(), ());
    }
    patch_blocks_rec(blocks, images_dir, failed_hashes, missing_urls, &mut seen_urls);
}

fn patch_blocks_rec(
    blocks: &mut [DocBlock],
    images_dir: &Path,
    failed_hashes: &HashSet<String>,
    missing_urls: &mut Vec<String>,
    seen_urls: &mut HashMap<String, ()>,
) {
    for block in blocks {
        match block {
            DocBlock::Paragraph { spans, .. } | DocBlock::Heading { spans, .. } => {
                patch_inline_images(spans, images_dir, failed_hashes, missing_urls, seen_urls);
            }
            DocBlock::Table { headers, rows, .. } => {
                for cell in headers {
                    patch_inline_images(cell, images_dir, failed_hashes, missing_urls, seen_urls);
                }
                for row in rows {
                    for cell in row {
                        patch_inline_images(cell, images_dir, failed_hashes, missing_urls, seen_urls);
                    }
                }
            }
            DocBlock::Quote { blocks, .. } | DocBlock::Card { blocks, .. } => {
                patch_blocks_rec(blocks, images_dir, failed_hashes, missing_urls, seen_urls);
            }
            DocBlock::List { items, .. } => {
                for item in items {
                    patch_blocks_rec(item, images_dir, failed_hashes, missing_urls, seen_urls);
                }
            }
            DocBlock::Columns { cols } => {
                for col in cols {
                    patch_blocks_rec(col, images_dir, failed_hashes, missing_urls, seen_urls);
                }
            }
            DocBlock::Image {
                hash,
                source_url,
                local_path,
                failed,
                ..
            } => {
                let candidate = images_dir.join(format!("{hash}.png"));
                if candidate.is_file() {
                    *local_path = Some(candidate.to_string_lossy().into_owned());
                    *failed = false;
                } else if failed_hashes.contains(hash.as_str()) {
                    *failed = true;
                } else if let Some(url) = source_url.as_ref()
                    && !url.is_empty()
                    && seen_urls.insert(url.clone(), ()).is_none()
                {
                    missing_urls.push(url.clone());
                }
            }
            DocBlock::Media {
                poster_hash,
                poster_url,
                poster_local_path,
                ..
            } => {
                if let Some(phash) = poster_hash.as_ref() {
                    let candidate = images_dir.join(format!("{phash}.png"));
                    if candidate.is_file() {
                        *poster_local_path = Some(candidate.to_string_lossy().into_owned());
                    } else if !failed_hashes.contains(phash.as_str())
                        && let Some(purl) = poster_url.as_ref()
                        && !purl.is_empty()
                        && seen_urls.insert(purl.clone(), ()).is_none()
                    {
                        missing_urls.push(purl.clone());
                    }
                }
            }
            DocBlock::CodeBlock { .. }
            | DocBlock::Rule
            | DocBlock::ButtonLink { .. }
            | DocBlock::BarChart { .. }
            | DocBlock::SegmentedBar { .. } => {}
        }
    }
}

fn patch_inline_images(
    spans: &mut [InlineSpan],
    images_dir: &Path,
    failed_hashes: &HashSet<String>,
    missing_urls: &mut Vec<String>,
    seen_urls: &mut HashMap<String, ()>,
) {
    for span in spans {
        if let InlineSpan::InlineImage {
            hash,
            source_url,
            local_path,
            failed,
            ..
        } = span
        {
            let candidate = images_dir.join(format!("{hash}.png"));
            if candidate.is_file() {
                *local_path = Some(candidate.to_string_lossy().into_owned());
                *failed = false;
            } else if failed_hashes.contains(hash.as_str()) {
                *failed = true;
            } else if let Some(url) = source_url.as_ref()
                && !url.is_empty()
                && seen_urls.insert(url.clone(), ()).is_none()
            {
                missing_urls.push(url.clone());
            }
        }
    }
}

// =============================================================================
// Server-Side RSS Filter & Date / FTS5 Query Parsing
// =============================================================================

#[derive(Debug)]
enum RssQueryCond {
    Seen(bool),
    FeedTitle { needle: String, negated: bool },
    FeedId { id: String, negated: bool },
    Author { needle: String, negated: bool },
    DateRange {
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        negated: bool,
    },
}

#[derive(Default)]
struct ParsedRssQuery {
    text_terms: Vec<String>,
    conditions: Vec<RssQueryCond>,
}

fn tokenize_query(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in input.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            cur.push(ch);
        } else if ch.is_whitespace() && !in_quotes {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn parse_rss_query(input: &str) -> ParsedRssQuery {
    let mut out = ParsedRssQuery::default();
    for raw in tokenize_query(input) {
        if let Some(rest) = raw.strip_prefix('@') {
            let (negated, expr) = if let Some(after) = strip_prefix_ci(rest, "not:") {
                (true, after)
            } else {
                (false, rest)
            };
            if expr.eq_ignore_ascii_case("unseen") {
                out.conditions.push(RssQueryCond::Seen(negated));
                continue;
            }
            if expr.eq_ignore_ascii_case("seen") {
                out.conditions.push(RssQueryCond::Seen(!negated));
                continue;
            }
            if let Some((op, val)) = parse_date_expr(expr) {
                if let Some((start_ms, end_ms)) = resolve_date_bounds(op, val) {
                    out.conditions.push(RssQueryCond::DateRange {
                        start_ms,
                        end_ms,
                        negated,
                    });
                }
                continue;
            }
            if let Some((tag, val_raw)) = expr.split_once(':') {
                let val = val_raw.trim_matches('"').trim();
                if val.is_empty() {
                    continue;
                }
                if tag.eq_ignore_ascii_case("feed") {
                    out.conditions.push(RssQueryCond::FeedTitle {
                        needle: val.to_string(),
                        negated,
                    });
                    continue;
                }
                if tag.eq_ignore_ascii_case("feed_id") {
                    out.conditions.push(RssQueryCond::FeedId {
                        id: val.to_string(),
                        negated,
                    });
                    continue;
                }
                if tag.eq_ignore_ascii_case("author") {
                    out.conditions.push(RssQueryCond::Author {
                        needle: val.to_string(),
                        negated,
                    });
                    continue;
                }
            }
        } else {
            let cleaned = raw.trim_matches('"').trim();
            if !cleaned.is_empty() {
                out.text_terms.push(cleaned.to_string());
            }
        }
    }
    out
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(&s[prefix.len()..])
}

#[derive(Clone, Copy)]
enum DateOp {
    Eq,
    Gt,
    Gte,
    Lt,
    Lte,
}

fn parse_date_expr(expr: &str) -> Option<(DateOp, &str)> {
    let rest = strip_prefix_ci(expr, "date")?;
    if let Some(v) = rest.strip_prefix(">=") {
        Some((DateOp::Gte, v.trim_matches('"')))
    } else if let Some(v) = rest.strip_prefix("<=") {
        Some((DateOp::Lte, v.trim_matches('"')))
    } else if let Some(v) = rest.strip_prefix('>') {
        Some((DateOp::Gt, v.trim_matches('"')))
    } else if let Some(v) = rest.strip_prefix('<') {
        Some((DateOp::Lt, v.trim_matches('"')))
    } else if let Some(v) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('=')) {
        Some((DateOp::Eq, v.trim_matches('"')))
    } else {
        None
    }
}

/// Parses `YYYY-MM-DD`, `YYYY-MM`, `YYYY`, `today`, or `yesterday` into half-open local-time `[start_ms, end_ms)`.
fn parse_date_span(val: &str) -> Option<(i64, i64)> {
    let v = val.trim();
    if v.eq_ignore_ascii_case("today") {
        let d = Local::now().date_naive();
        return day_span(d, d + Duration::days(1));
    }
    if v.eq_ignore_ascii_case("yesterday") {
        let d = Local::now().date_naive() - Duration::days(1);
        return day_span(d, d + Duration::days(1));
    }
    if let Ok(d) = NaiveDate::parse_from_str(v, "%Y-%m-%d") {
        return day_span(d, d + Duration::days(1));
    }
    if v.len() == 7
        && v.as_bytes()[4] == b'-'
        && let (Ok(y), Ok(m)) = (v[..4].parse::<i32>(), v[5..7].parse::<u32>())
        && let Some(start) = NaiveDate::from_ymd_opt(y, m, 1)
    {
        let next = if m == 12 {
            NaiveDate::from_ymd_opt(y + 1, 1, 1)?
        } else {
            NaiveDate::from_ymd_opt(y, m + 1, 1)?
        };
        return day_span(start, next);
    }
    if v.len() == 4
        && let Ok(y) = v.parse::<i32>()
        && let Some(start) = NaiveDate::from_ymd_opt(y, 1, 1)
        && let Some(next) = NaiveDate::from_ymd_opt(y + 1, 1, 1)
    {
        return day_span(start, next);
    }
    None
}

fn format_local_iso_day(ms: i64) -> String {
    if let Some(dt) = Local.timestamp_millis_opt(ms).single() {
        format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day())
    } else if let Some(dt) = Utc.timestamp_millis_opt(ms).single() {
        format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day())
    } else {
        String::new()
    }
}

#[cfg(test)]
thread_local! {
    static TEST_REBUILD_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_test_rebuild_hook() {
    TEST_REBUILD_HOOK.with(|slot| {
        if let Some(cb) = slot.borrow_mut().as_mut() {
            cb();
        }
    });
}

fn day_span(start: NaiveDate, end_excl: NaiveDate) -> Option<(i64, i64)> {
    let to_ms = |d: NaiveDate| -> Option<i64> {
        let local_dt = Local
            .with_ymd_and_hms(d.year(), d.month(), d.day(), 0, 0, 0)
            .earliest()
            .or_else(|| {
                Local
                    .with_ymd_and_hms(d.year(), d.month(), d.day(), 1, 0, 0)
                    .earliest()
            });
        if let Some(dt) = local_dt {
            Some(dt.timestamp_millis())
        } else {
            Utc.with_ymd_and_hms(d.year(), d.month(), d.day(), 0, 0, 0)
                .single()
                .map(|dt| dt.timestamp_millis())
        }
    };
    Some((to_ms(start)?, to_ms(end_excl)?))
}

fn clamp_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn resolve_date_bounds(op: DateOp, val: &str) -> Option<(Option<i64>, Option<i64>)> {
    let (lo, hi) = parse_date_span(val)?;
    match op {
        DateOp::Eq => Some((Some(lo), Some(hi))),
        DateOp::Gte => Some((Some(lo), None)),
        DateOp::Gt => Some((Some(hi), None)),
        DateOp::Lt => Some((None, Some(lo))),
        DateOp::Lte => Some((None, Some(hi))),
    }
}

fn build_fts_query(terms: &[String]) -> String {
    let mut parts = Vec::new();
    for term in terms {
        // Split on whitespace/punctuation into clean quoted FTS5 prefix tokens.
        for word in term
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|w| !w.is_empty())
        {
            let escaped = word.replace('"', "\"\"");
            parts.push(format!("\"{escaped}\"*"));
        }
    }
    parts.join(" AND ")
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use superapp_core::default_registry;
    use superapp_storage::sync_meta::{
        ApplyBatchInput, ApplyBatchOutcome, LwwCell, SyncBatch, SyncOp, apply_verified_batch,
    };
    use superapp_storage::verify_schema_parity;

    #[test]
    fn rss_sqlite_schema_matches_declarative_registry_100_percent() {
        let db = RssDb::open_in_memory().unwrap();
        let reg = default_registry();
        if let Err(errs) = verify_schema_parity(db.conn(), reg, "rss") {
            panic!("RSS schema parity failed:\n{}", errs.join("\n"));
        }
    }

    #[test]
    fn pre_arriving_synced_seen_mark_and_peer_feed_converge_cleanly() {
        let db = RssDb::open_in_memory().unwrap();
        let reg = default_registry();
        let feed_url = "https://example.com/feed.xml";
        let fid = feed_id_for_url(feed_url);
        let aid = article_id_for(feed_url, "item-1");

        // Configure a local sync account so remote apply works.
        db.conn()
            .execute(
                "UPDATE sync_self SET account_id = 'acc-1', sync_epoch = 1",
                [],
            )
            .unwrap();

        // 1. Peer sends a read mark BEFORE this device even subscribes or fetches the article!
        let batch1 = SyncBatch {
            v: 1,
            batch_id: "b1".into(),
            origin: "peer-device-11111111111111111111".into(),
            origin_seq: 1,
            created_hlc: 1_700_000_000_000i64 << 16,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![
                SyncOp::SetCols {
                    tbl: "rss_seen".into(),
                    row_id: aid.clone(),
                    cells: vec![
                        LwwCell { col: "feed_id".into(), val: Value::String(fid.clone()), hlc: 1_700_000_000_001i64 << 16, writer_origin: None },
                        LwwCell { col: "feed_url".into(), val: Value::String(feed_url.into()), hlc: 1_700_000_000_001i64 << 16, writer_origin: None },
                        LwwCell { col: "guid".into(), val: Value::String("item-1".into()), hlc: 1_700_000_000_001i64 << 16, writer_origin: None },
                        LwwCell { col: "seen".into(), val: Value::from(1i64), hlc: 1_700_000_000_001i64 << 16, writer_origin: None },
                        LwwCell { col: "updated_ms".into(), val: Value::from(1_700_000_000_001i64), hlc: 1_700_000_000_001i64 << 16, writer_origin: None },
                    ],
                },
                SyncOp::SetCols {
                    tbl: "rss_feeds".into(),
                    row_id: fid.clone(),
                    cells: vec![
                        LwwCell { col: "url".into(), val: Value::String(feed_url.into()), hlc: 1_700_000_000_002i64 << 16, writer_origin: None },
                        LwwCell { col: "title".into(), val: Value::String("Peer Feed".into()), hlc: 1_700_000_000_002i64 << 16, writer_origin: None },
                        LwwCell { col: "subscribed".into(), val: Value::from(1i64), hlc: 1_700_000_000_002i64 << 16, writer_origin: None },
                        LwwCell { col: "created_ms".into(), val: Value::from(1_700_000_000_002i64), hlc: 1_700_000_000_002i64 << 16, writer_origin: None },
                        LwwCell { col: "updated_ms".into(), val: Value::from(1_700_000_000_002i64), hlc: 1_700_000_000_002i64 << 16, writer_origin: None },
                    ],
                },
            ],
        };
        let outcome = apply_verified_batch(
            db.conn(),
            reg,
            &ApplyBatchInput {
                account_id: "acc-1",
                sync_epoch: 1,
                log_gen: 1,
                server_seq: 1,
                batch: &batch1,
                compressed_bytes: &[],
                raw_ciphertext: &[],
                now_ms: 1_700_000_000_500,
                rebase_apply_mode: false,
                force_apply_as_remote: false,
                advance_cursor: true,
            },
        )
        .unwrap();
        assert!(matches!(outcome, ApplyBatchOutcome::Applied(_)));

        // Peer-added feed is immediately queued for local refresh!
        let due = db.next_due_feed().unwrap().expect("peer feed should be due");
        assert_eq!(due.feed_id, fid);
        assert_ne!(due.requested_seq, due.completed_seq);

        // 2. When local worker fetches the feed, item-1 immediately picks up the pre-arrived seen=1 mark!
        let parsed = crate::parse::parse_feed(
            br#"<rss version="2.0"><channel><title>Real Title</title>
                <item><guid>item-1</guid><title>Old Read</title><pubDate>Fri, 28 Aug 2026 08:00:00 GMT</pubDate><description>Read on phone</description></item>
                <item><guid>item-2</guid><title>Unread Story</title><pubDate>Sat, 29 Aug 2026 08:00:00 GMT</pubDate><description>Contains quantum telemetry</description></item>
            </channel></rss>"#,
            feed_url,
            None,
        )
        .unwrap();
        db.ingest_fetched_feed(&fid, feed_url, &parsed, "e1", "", 1_700_000_001_000, Some(due.requested_seq))
            .unwrap();

        let unseen = db.query_articles("@unseen", 50).unwrap();
        assert_eq!(unseen.len(), 1);
        assert_eq!(unseen[0].title, "Unread Story");

        // 3. FTS5 matches plain body text!
        let fts_hits = db.query_articles("quantum", 50).unwrap();
        assert_eq!(fts_hits.len(), 1);
        assert_eq!(fts_hits[0].title, "Unread Story");

        // 4. Date filter works cleanly.
        let aug29 = db.query_articles("@date>=2026-08-29", 50).unwrap();
        assert_eq!(aug29.len(), 1);
        assert_eq!(aug29[0].title, "Unread Story");

        // 5. Remote unseen update projects immediately onto already-fetched rss_articles!
        let batch2 = SyncBatch {
            v: 1,
            batch_id: "b2".into(),
            origin: "peer-device-11111111111111111111".into(),
            origin_seq: 2,
            created_hlc: 1_700_000_002_000i64 << 16,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![SyncOp::SetCols {
                tbl: "rss_seen".into(),
                row_id: aid.clone(),
                cells: vec![
                    LwwCell { col: "seen".into(), val: Value::from(0i64), hlc: 1_700_000_002_001i64 << 16, writer_origin: None },
                    LwwCell { col: "updated_ms".into(), val: Value::from(1_700_000_002_001i64), hlc: 1_700_000_002_001i64 << 16, writer_origin: None },
                ],
            }],
        };
        apply_verified_batch(
            db.conn(),
            reg,
            &ApplyBatchInput {
                account_id: "acc-1",
                sync_epoch: 1,
                log_gen: 1,
                server_seq: 2,
                batch: &batch2,
                compressed_bytes: &[],
                raw_ciphertext: &[],
                now_ms: 1_700_000_002_500,
                rebase_apply_mode: false,
                force_apply_as_remote: false,
                advance_cursor: true,
            },
        )
        .unwrap();
        let unseen2 = db.query_articles("@unseen", 50).unwrap();
        assert_eq!(unseen2.len(), 2);
        assert_eq!(unseen2[0].title, "Old Read", "oldest-first order preserved");
    }

    #[test]
    fn doc_version_bump_rebuilds_cached_article_from_raw_without_refetch() {
        let db = RssDb::open_in_memory().unwrap();
        let url = "https://example.com/feed.xml";
        let parsed = crate::parse::parse_feed(
            br#"<rss version="2.0"><channel><title>Blog</title>
                <item><guid>g1</guid><title>Post</title><link>https://example.com/p/1</link>
                <description><![CDATA[<p>Fresh <strong>prose</strong> and <a href="./sub">link</a></p>]]></description></item>
            </channel></rss>"#,
            url,
            None,
        )
        .unwrap();
        let (fid, _, _) = db.subscribe_feed(url, "Blog", Some((&parsed, "", "")), 1000).unwrap();
        let aid = article_id_for(url, "g1");
        // Simulate an older cached DOC_VERSION with empty reader_doc_json.
        db.conn()
            .execute(
                "UPDATE rss_articles SET reader_doc_json = '', doc_version = 1 WHERE id = ?1",
                params![&aid],
            )
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let (detail, _) = db
            .load_article_detail(&aid, tmp.path(), &HashSet::new())
            .unwrap()
            .expect("article should rebuild");
        assert!(detail.has_body);
        assert!(!detail.reader_doc.blocks.is_empty());
        assert_eq!(detail.reader_doc.mode, DocMode::Original);
        let ver: i64 = db
            .conn()
            .query_row("SELECT doc_version FROM rss_articles WHERE id = ?1", params![&aid], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, RSS_DOC_VERSION as i64);

        // Soft-unsubscribing hides the article cleanly without deleting cache.
        db.set_feeds_subscribed(std::slice::from_ref(&fid), false, 2000).unwrap();
        assert!(
            db.load_article_detail(&aid, tmp.path(), &HashSet::new())
                .unwrap()
                .is_none()
        );
        // Re-subscribing restores cached article & read state.
        db.set_feeds_subscribed(&[fid], true, 3000).unwrap();
        assert!(
            db.load_article_detail(&aid, tmp.path(), &HashSet::new())
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn resubscribe_after_out_of_order_unsubscribe_converges_created_ms_across_peers() {
        use superapp_core::default_registry;
        use superapp_storage::sync_meta::{
            ApplyBatchInput, LwwCell, SyncBatch, SyncOp, apply_verified_batch,
        };
        use serde_json::Value;

        let db_a = RssDb::open_in_memory().unwrap();
        let db_b = RssDb::open_in_memory().unwrap();
        for db in [&db_a, &db_b] {
            db.conn()
                .execute(
                    "UPDATE sync_self SET account_id = 'acc-1', sync_epoch = 1",
                    [],
                )
                .unwrap();
        }
        let reg = default_registry();

        let feed_url = "https://conv.example/feed.xml";
        let feed_id = feed_id_for_url(feed_url);

        // 1. Out-of-order unsubscribe arrives on Device A BEFORE any subscribe -> row inserted with created_ms=0!
        let unsub_batch = SyncBatch {
            v: 1,
            batch_id: "b-unsub".into(),
            origin: "peer-device-11111111111111111111".into(),
            origin_seq: 1,
            created_hlc: 1_700_000_001_000i64 << 16,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![SyncOp::SetCols {
                tbl: "rss_feeds".into(),
                row_id: feed_id.clone(),
                cells: vec![
                    LwwCell { col: "url".into(), val: Value::String(feed_url.into()), hlc: 1_700_000_001_001i64 << 16, writer_origin: None },
                    LwwCell { col: "subscribed".into(), val: Value::from(0i64), hlc: 1_700_000_001_001i64 << 16, writer_origin: None },
                ],
            }],
        };
        for db in [&db_a, &db_b] {
            apply_verified_batch(
                db.conn(),
                reg,
                &ApplyBatchInput {
                    account_id: "acc-1",
                    sync_epoch: 1,
                    log_gen: 1,
                    server_seq: 1,
                    batch: &unsub_batch,
                    compressed_bytes: &[],
                    raw_ciphertext: &[],
                    now_ms: 1_700_000_001_500,
                    rebase_apply_mode: false,
                    force_apply_as_remote: false,
                    advance_cursor: true,
                },
            )
            .unwrap();
        }
        let a_pre: i64 = db_a
            .conn()
            .query_row("SELECT created_ms FROM rss_feeds WHERE id = ?1", params![&feed_id], |r| r.get(0))
            .unwrap();
        assert_eq!(a_pre, 0);

        // 2. Device A re-subscribes locally -> both local SQL AND SyncTx outbox record created_ms = 1_700_000_010_000!
        let resub_now = 1_700_000_010_000i64;
        db_a.subscribe_feed(feed_url, "Conv Feed", None, resub_now).unwrap();
        let a_post: i64 = db_a
            .conn()
            .query_row("SELECT created_ms FROM rss_feeds WHERE id = ?1", params![&feed_id], |r| r.get(0))
            .unwrap();
        assert_eq!(a_post, resub_now, "ON CONFLICT must persist updated created_ms locally!");

        // Replay Device A's outbox batch onto Device B -> BOTH devices MUST converge to identical created_ms!
        let compressed: Vec<u8> = db_a
            .conn()
            .query_row("SELECT payload_compressed FROM sync_outbox ORDER BY seq DESC LIMIT 1", [], |r| r.get(0))
            .unwrap();
        let (batch_from_a, _) = superapp_storage::sync_meta::decompress_batch_bounded(
            &compressed,
            2 * 1024 * 1024,
        )
        .unwrap();
        apply_verified_batch(
            db_b.conn(),
            reg,
            &ApplyBatchInput {
                account_id: "acc-1",
                sync_epoch: 1,
                log_gen: 1,
                server_seq: 2,
                batch: &batch_from_a,
                compressed_bytes: &[],
                raw_ciphertext: &[],
                now_ms: resub_now + 500,
                rebase_apply_mode: false,
                force_apply_as_remote: false,
                advance_cursor: true,
            },
        )
        .unwrap();

        let b_post: i64 = db_b
            .conn()
            .query_row("SELECT created_ms FROM rss_feeds WHERE id = ?1", params![&feed_id], |r| r.get(0))
            .unwrap();
        assert_eq!(a_post, b_post, "local & peer created_ms MUST converge identically");

        // 3. Also verify OPML re-import updates created_ms on conflict identically!
        let opml_url = "https://opml-conv.example/rss.xml";
        let opml_id = feed_id_for_url(opml_url);
        db_a.conn()
            .execute(
                "INSERT INTO rss_feeds (id, url, title, subscribed, created_ms, updated_ms) VALUES (?1, ?2, '', 0, 0, 100)",
                params![&opml_id, opml_url],
            )
            .unwrap();
        let opml_now = 1_700_000_020_000i64;
        db_a.import_opml_subscriptions(
            &[crate::opml::OpmlSubscription {
                url: opml_url.into(),
                title: "OPML Feed".into(),
            }],
            0,
            opml_now,
        )
        .unwrap();
        let opml_created: i64 = db_a
            .conn()
            .query_row("SELECT created_ms FROM rss_feeds WHERE id = ?1", params![&opml_id], |r| r.get(0))
            .unwrap();
        assert_eq!(opml_created, opml_now, "OPML ON CONFLICT must persist updated created_ms");
    }

    #[test]
    fn unchanged_refresh_skips_rewrite_and_cas_guards_concurrent_rebuild() {
        let db = RssDb::open_in_memory().unwrap();
        let url = "https://unchanged.example/feed.xml";
        let xml_v1 = br#"<rss version="2.0"><channel><title>Alpha Blog</title>
            <item><guid>g1</guid><title>Story</title><link>https://unchanged.example/1</link>
            <description><![CDATA[<p>Original paragraph one</p>]]></description></item>
        </channel></rss>"#;
        let parsed_v1 = crate::parse::parse_feed(xml_v1, url, None).unwrap();
        let (fid, _, first_count) = db
            .subscribe_feed(url, "Alpha Blog", Some((&parsed_v1, "\"e1\"", "")), 1000)
            .unwrap();
        assert_eq!(first_count, 1);
        let aid = article_id_for(url, "g1");

        // Newly ingested articles are always rendered in DocMode::Original (like Mail).
        let tmp = tempfile::tempdir().unwrap();
        let (detail, _) = db
            .load_article_detail(&aid, tmp.path(), &HashSet::new())
            .unwrap()
            .unwrap();
        assert_eq!(detail.reader_doc.mode, DocMode::Original);

        // Re-ingesting the EXACT SAME feed content must skip rewriting unchanged rows!
        let second_count = db
            .ingest_fetched_feed(&fid, url, &parsed_v1, "\"e1\"", "", 2000, None)
            .unwrap();
        assert_eq!(second_count, 0, "unchanged feed items must be skipped with zero UPDATE churn");

        // Renaming the feed while article content stays unchanged MUST refresh FTS feed_title!
        let xml_renamed = br#"<rss version="2.0"><channel><title>Omega Dispatch</title>
            <item><guid>g1</guid><title>Story</title><link>https://unchanged.example/1</link>
            <description><![CDATA[<p>Original paragraph one</p>]]></description></item>
        </channel></rss>"#;
        let parsed_renamed = crate::parse::parse_feed(xml_renamed, url, None).unwrap();
        db.ingest_fetched_feed(&fid, url, &parsed_renamed, "\"e2\"", "", 3000, None)
            .unwrap();
        let fts_hits = db.query_articles("Omega", 50).unwrap();
        assert_eq!(fts_hits.len(), 1, "FTS feed_title must update when feed title changes");
    }

    #[test]
    fn two_connection_cas_rebuild_interleaving_preserves_newer_body_and_fts_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("cas_interleave.db");
        let db_reader = RssDb::open(&db_path).unwrap();
        let db_writer = RssDb::open(&db_path).unwrap();

        let url = "https://cas.example/feed.xml";
        let xml_v1 = br#"<rss version="2.0"><channel><title>Old Feed Name</title>
            <item><guid>c1</guid><title>Old Title</title><link>https://cas.example/1</link>
            <description><![CDATA[<p>Old body keyword_alpha</p>]]></description></item>
            <item><guid>c2</guid><title>Meta Old Title</title><link>https://cas.example/2</link>
            <description><![CDATA[<p>Stable body keyword_beta</p>]]></description></item>
        </channel></rss>"#;
        let parsed_v1 = crate::parse::parse_feed(xml_v1, url, None).unwrap();
        let (fid, _, _) = db_reader
            .subscribe_feed(url, "Old Feed Name", Some((&parsed_v1, "", "")), 1000)
            .unwrap();
        let aid_body = article_id_for(url, "c1");
        let aid_meta = article_id_for(url, "c2");

        // Force both articles into stale DOC_VERSION so load_article_detail triggers CAS rebuild.
        db_reader
            .conn()
            .execute("UPDATE rss_articles SET reader_doc_json = '', doc_version = 1", [])
            .unwrap();

        // Case 1: Concurrent RefreshWorker on connection 2 updates raw_content of `c1`
        // BETWEEN db_reader's initial SELECT and its BEGIN IMMEDIATE CAS UPDATE!
        let db_path_c1 = db_path.clone();
        let fid_c1 = fid.clone();
        TEST_REBUILD_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                let w = RssDb::open(&db_path_c1).unwrap();
                let xml_v2 = br#"<rss version="2.0"><channel><title>Old Feed Name</title>
                    <item><guid>c1</guid><title>New Body Title</title><link>https://cas.example/1</link>
                    <description><![CDATA[<p>Fresh refreshed keyword_gamma</p>]]></description></item>
                </channel></rss>"#;
                let p2 = crate::parse::parse_feed(xml_v2, url, None).unwrap();
                w.ingest_fetched_feed(&fid_c1, url, &p2, "", "", 2000, None)
                    .unwrap();
            }));
        });
        let (detail_c1, _) = db_reader
            .load_article_detail(&aid_body, tmp.path(), &HashSet::new())
            .unwrap()
            .unwrap();
        TEST_REBUILD_HOOK.with(|slot| *slot.borrow_mut() = None);

        // CAS MUST have detected the concurrent body update, retried, and preserved `keyword_gamma`!
        assert_eq!(detail_c1.title, "New Body Title");
        assert_eq!(db_writer.query_articles("keyword_gamma", 10).unwrap().len(), 1);
        assert!(db_writer.query_articles("keyword_alpha", 10).unwrap().is_empty());

        // Case 2: Concurrent metadata-only refresh (SAME raw_content, renamed title + feed_title) on `c2`!
        let db_path_c2 = db_path.clone();
        let fid_c2 = fid.clone();
        TEST_REBUILD_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                let w = RssDb::open(&db_path_c2).unwrap();
                let xml_v3 = br#"<rss version="2.0"><channel><title>Renamed Feed Delta</title>
                    <item><guid>c2</guid><title>Meta Fresh Title Epsilon</title><link>https://cas.example/2</link>
                    <description><![CDATA[<p>Stable body keyword_beta</p>]]></description></item>
                </channel></rss>"#;
                let p3 = crate::parse::parse_feed(xml_v3, url, None).unwrap();
                w.ingest_fetched_feed(&fid_c2, url, &p3, "", "", 3000, None)
                    .unwrap();
            }));
        });
        let (detail_c2, _) = db_reader
            .load_article_detail(&aid_meta, tmp.path(), &HashSet::new())
            .unwrap()
            .unwrap();
        TEST_REBUILD_HOOK.with(|slot| *slot.borrow_mut() = None);

        // Re-reading metadata inside BEGIN IMMEDIATE MUST preserve newer title & feed_title in FTS!
        assert_eq!(detail_c2.title, "Meta Fresh Title Epsilon");
        assert_eq!(detail_c2.feed_title, "Renamed Feed Delta");
        assert_eq!(db_writer.query_articles("Epsilon", 10).unwrap().len(), 1);
        assert_eq!(
            db_writer.query_articles("Delta", 10).unwrap().len(),
            2,
            "feed rename updates FTS feed_title for both cached articles in the feed"
        );
    }

    #[test]
    fn opml_oversized_title_prevalidates_atomically_across_205_feeds() {
        let db = RssDb::open_in_memory().unwrap();
        let mut feeds = Vec::new();
        for i in 0..205usize {
            let title = if i == 200 {
                // Feed #201 has an oversized 450 KiB title (previously exceeded SyncTx per-op 384 KiB cap after chunk 1 committed!)
                "X".repeat(450 * 1024)
            } else {
                format!("Feed {i}")
            };
            feeds.push(crate::opml::OpmlSubscription {
                url: format!("https://bulk-{i}.example/rss.xml"),
                title,
            });
        }
        let res = db.import_opml_subscriptions(&feeds, 0, 5000).unwrap();
        assert_eq!(res.added, 205);
        assert_eq!(res.added_feed_ids.len(), 205);
        let stored_len: i64 = db
            .conn()
            .query_row(
                "SELECT length(title) FROM rss_feeds WHERE url = 'https://bulk-200.example/rss.xml'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(stored_len <= 512, "oversized OPML title must be clamped <=512 bytes");
    }

    #[test]
    fn migration_v2_invalidates_stale_v5_docs_and_rebuilds_on_open() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("superapp.db");
        let db = RssDb::open(&db_path).unwrap();
        let url = "https://mig.example/feed.xml";
        let parsed = crate::parse::parse_feed(
            br#"<rss version="2.0"><channel><title>MigBlog</title>
                <item><guid>m1</guid><title>Entry</title><link>https://mig.example/1</link>
                <description><![CDATA[<p>Hello <b>RSS</b></p><table><tr><td>Cell</td></tr></table>]]></description></item>
            </channel></rss>"#,
            url,
            None,
        )
        .unwrap();
        let _ = db
            .subscribe_feed(url, "MigBlog", Some((&parsed, "", "")), 1000)
            .unwrap();
        let aid = article_id_for(url, "m1");

        let v5_doc_json = r#"{"mode":"Original","blocks":[{"Paragraph":{"align":"Left","spans":[{"Text":{"text":"Old"}}]}}],"fallback_note":null}"#;
        assert!(serde_json::from_str::<RichDoc>(v5_doc_json).is_err());

        db.conn()
            .execute(
                "UPDATE rss_articles SET reader_doc_json = ?1, original_doc_json = ?1, doc_version = 6 WHERE id = ?2",
                params![v5_doc_json, &aid],
            )
            .unwrap();
        set_app_migration_version(db.conn(), "rss", 1).unwrap();
        drop(db);

        let db2 = RssDb::open(&db_path).unwrap();
        assert_eq!(
            app_migration_version(db2.conn(), "rss").unwrap(),
            RSS_APP_MIGRATION_VERSION
        );
        let (stored_reader, stored_orig): (String, Option<String>) = db2
            .conn()
            .query_row(
                "SELECT reader_doc_json, original_doc_json FROM rss_articles WHERE id = ?1",
                params![&aid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(stored_reader.is_empty());
        assert!(stored_orig.is_none());

        let (detail, _) = db2
            .load_article_detail(&aid, tmp.path(), &HashSet::new())
            .unwrap()
            .expect("article should rebuild on open");
        assert!(!detail.reader_doc.blocks.is_empty());
        let ver: i64 = db2
            .conn()
            .query_row(
                "SELECT doc_version FROM rss_articles WHERE id = ?1",
                params![&aid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ver, RSS_DOC_VERSION as i64);
    }
}
