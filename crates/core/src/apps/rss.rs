//! Production RSS Reader panels built strictly from Superapp v2's semantic Universal UI bricks:
//! - `rss.articles`  (oldest-first reading queue, default `@unseen`, FTS5 + `@tag` filtering)
//! - `rss.article`   (shared native `RichDocument` original-layout reader with `o` open in browser, `u` toggle unread, inline `<video>`/`<audio>`)
//! - `rss.feeds`     (flat alphabetical subscriptions with unseen counts, `@failed` filter, batch unsubscribe + 10s Undo)
//! - `rss.add_feed`  (direct feed URL or website auto-discovery with inline multi-feed picker)
//! - `rss.import`    (OPML file path or pasted XML batch import with 10s Undo)

use crate::effects::Effect;
use crate::listview::{FilterTagDef, ListRow, ListState, sanitize_single_line};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::rss_model::{RssArticleDetail, RssArticleSummary, RssDiscoveredFeed, RssFeedSummary};
use crate::ui::{
    Align, Brick, DocBlock, DocMode, FormField, InlineSpan, InlineStat, MediaKind, MetaEntry,
    NavTarget, RichDoc, TextKind, TextRunBlock, Tone, UiDocument,
};

use super::{
    ActionEffect, ActionOutcome, DemoStore, PanelInstance, PanelState, dedup_preserve_order,
    sql_escape,
};

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "rss.articles" => {
            let is_root_queue = key.arg.is_empty();
            let initial_filter = if is_root_queue {
                if store.rss_live_mode {
                    store.rss.persisted_filter.clone()
                } else {
                    "@unseen".to_string()
                }
            } else {
                key.arg.clone()
            };
            let mut list = ListState::new(
                "rss_articles",
                "Filter (@unseen @seen @feed: @author: @date: or search body)",
            );
            list.set_filter(initial_filter);
            (
                PanelWidth::new(5),
                PanelState::RssArticles {
                    is_root_queue,
                    list,
                },
            )
        }
        "rss.article" => (
            PanelWidth::new(6),
            PanelState::RssArticle {
                article_id: key.arg.clone(),
                unavailable: false,
            },
        ),
        "rss.feeds" => (
            PanelWidth::new(5),
            PanelState::RssFeeds {
                list: ListState::new("rss_feeds", "Filter feeds (@failed)"),
            },
        ),
        "rss.add_feed" => (
            PanelWidth::new(5),
            PanelState::RssAddFeed {
                url_input: key.arg.clone(),
                status: String::new(),
                error: String::new(),
                submitted: false,
                choices: Vec::new(),
                choices_list: ListState::new("rss_discovery", "Filter discovered feeds"),
            },
        ),
        _ => (
            PanelWidth::new(5),
            PanelState::RssImport {
                input: key.arg.clone(),
                status: String::new(),
                error: String::new(),
                submitted: false,
            },
        ),
    }
}

pub(super) fn panel_title(state: &PanelState, store: &DemoStore) -> String {
    match state {
        PanelState::RssArticles { .. } => "RSS".into(),
        PanelState::RssFeeds { .. } => "Feeds".into(),
        PanelState::RssAddFeed { .. } => "Add Feed".into(),
        PanelState::RssImport { .. } => "Import OPML".into(),
        PanelState::RssArticle { article_id, .. } => store
            .rss_article_cache
            .get(article_id)
            .map(|a| a.title.clone())
            .or_else(|| {
                store
                    .rss
                    .articles
                    .iter()
                    .find(|a| a.id == *article_id)
                    .map(|a| a.title.clone())
            })
            .unwrap_or_else(|| "Article".into()),
        _ => "RSS".into(),
    }
}

pub(super) fn articles_list_source(
    filter: &str,
    store: &DemoStore,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let feed_suggestions = dedup_preserve_order(store.rss.feeds.iter().map(|f| f.title.clone()));
    let feed_id_suggestions: Vec<String> = store.rss.feeds.iter().map(|f| f.id.clone()).collect();
    let source_articles = store.rss.articles_for_filter(filter, store.rss_live_mode);
    let author_suggestions = if !store.rss.authors.is_empty() {
        store.rss.authors.clone()
    } else {
        dedup_preserve_order(
            source_articles
                .iter()
                .map(|a| a.author.clone())
                .filter(|a| !a.is_empty()),
        )
    };

    let tags = vec![
        FilterTagDef::boolean("unseen", "Not yet read"),
        FilterTagDef::boolean("seen", "Already read"),
        FilterTagDef::valued("feed", "Feed title", feed_suggestions),
        FilterTagDef::valued("feed_id", "Exact feed ID", feed_id_suggestions),
        FilterTagDef::valued("author", "Article author", author_suggestions),
        FilterTagDef::date("date", "Publication date (=, >, >=, <, <=)"),
    ];

    let has_server_only_predicates =
        filter_has_plain_text_terms(filter) || filter_has_relative_date_literal(filter);
    let rows = source_articles
        .iter()
        .map(|a| article_to_list_row(a, store.rss_live_mode, has_server_only_predicates, filter))
        .collect();

    (rows, tags)
}

fn filter_has_relative_date_literal(filter: &str) -> bool {
    let lower = filter.to_ascii_lowercase();
    lower.contains("today") || lower.contains("yesterday")
}

fn filter_has_plain_text_terms(filter: &str) -> bool {
    let mut in_quotes = false;
    let mut token = String::new();
    let mut has_plain = false;
    let check_tok = |t: &str, has_plain: &mut bool| {
        let trimmed = t.trim();
        if trimmed.is_empty() {
            return;
        }
        if !trimmed.starts_with('@') && !trimmed.starts_with("-@") {
            *has_plain = true;
        }
    };
    for ch in filter.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                token.push(ch);
            }
            c if c.is_whitespace() && !in_quotes => {
                check_tok(&token, &mut has_plain);
                token.clear();
            }
            _ => token.push(ch),
        }
    }
    check_tok(&token, &mut has_plain);
    has_plain
}

fn filter_seen_requirement_matches(filter: &str, seen: bool) -> bool {
    for raw in filter.split_whitespace() {
        match raw.to_ascii_lowercase().as_str() {
            "@unseen" | "-@seen" | "@not:seen" if seen => return false,
            "@seen" | "-@unseen" | "@not:unseen" if !seen => return false,
            _ => {}
        }
    }
    true
}

fn article_to_list_row(
    a: &RssArticleSummary,
    live_mode: bool,
    has_plain_search: bool,
    filter: &str,
) -> ListRow {
    let subtitle = if a.author.is_empty() {
        a.feed_title.clone()
    } else {
        format!("{} · {}", a.feed_title, a.author)
    };
    let meta = format_compact_date(a.published_ms);
    let date_iso = if !a.local_date.is_empty() {
        a.local_date.clone()
    } else {
        format_iso_day(a.published_ms)
    };
    let mut row = ListRow::new(&a.id, sanitize_single_line(&a.title))
        .subtitle(sanitize_single_line(&subtitle))
        .meta(meta)
        .unread(!a.seen)
        .target(NavTarget::new(
            "rss.article",
            &a.id,
            sanitize_single_line(&a.title),
        ))
        .search_blob(format!(
            "{} {} {} {}",
            a.feed_title, a.author, a.title, a.snippet
        ))
        .with_bool_tag(if a.seen { "seen" } else { "unseen" }, true)
        .with_field_tag("feed", &a.feed_title)
        .with_field_tag("feed_id", &a.feed_id)
        .with_field_tag("date", &date_iso);
    if !a.author.is_empty() {
        row = row.with_field_tag("author", &a.author);
    }
    if live_mode {
        // Keep SQLite's authoritative `published_ms ASC` order. Only mark `server_matched(true)`
        // when FTS5 plain-text search matched body_text AND the current seen state still satisfies
        // any `@unseen`/`@seen` filter (so newly-seen rows still trigger cursor retention cleanly!).
        let server_matched = has_plain_search && filter_seen_requirement_matches(filter, a.seen);
        row = row.server_matched(server_matched).server_ordered(true);
    }
    row
}

pub(super) fn feeds_list_source(store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let tags = vec![FilterTagDef::boolean("failed", "Last refresh failed")];
    let rows = store.rss.feeds.iter().map(feed_to_list_row).collect();
    (rows, tags)
}

fn feed_to_list_row(f: &RssFeedSummary) -> ListRow {
    let has_error = !f.error.trim().is_empty();
    let subtitle = if has_error {
        format!("Error: {}", sanitize_single_line(&f.error))
    } else {
        sanitize_single_line(&f.url)
    };
    let meta = if f.refreshing {
        "Refreshing…".to_string()
    } else if let Some(ms) = f.checked_ms {
        format_compact_date(ms)
    } else {
        "Pending".to_string()
    };
    let mut row = ListRow::new(&f.id, sanitize_single_line(&f.title))
        .subtitle(subtitle)
        .meta(meta)
        .unread(f.unseen_count > 0)
        .target(NavTarget::new(
            "rss.articles",
            format!("@unseen @feed_id:{}", f.id),
            sanitize_single_line(&f.title),
        ))
        .search_blob(format!("{} {} {}", f.title, f.url, f.error));
    if has_error {
        row = row.with_bool_tag("failed", true).badge("failed", Tone::Alert);
    } else if f.unseen_count > 0 {
        row = row.badge(f.unseen_count.to_string(), Tone::Neutral);
    }
    row
}

pub(super) fn discovery_choices_list_source(
    choices: &[RssDiscoveredFeed],
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = choices
        .iter()
        .map(|c| {
            ListRow::new(&c.url, sanitize_single_line(&c.title))
                .subtitle(sanitize_single_line(&c.url))
                .badge(&c.format, Tone::Neutral)
                .search_blob(format!("{} {} {}", c.title, c.url, c.format))
        })
        .collect();
    (rows, Vec::new())
}

pub(super) fn render_view(panel: &PanelInstance, store: &DemoStore) -> PanelView {
    match &panel.state {
        PanelState::RssArticles { list, .. } => render_articles(panel, list, store),
        PanelState::RssArticle {
            article_id,
            unavailable,
        } => render_article(panel, article_id, *unavailable, store),
        PanelState::RssFeeds { list } => render_feeds(panel, list, store),
        PanelState::RssAddFeed {
            url_input,
            status,
            error,
            submitted,
            choices,
            choices_list,
        } => render_add_feed(
            panel,
            url_input,
            status,
            error,
            *submitted,
            choices,
            choices_list,
        ),
        PanelState::RssImport {
            input,
            status,
            error,
            submitted,
        } => render_import(panel, input, status, error, *submitted),
        _ => super::empty_panel_view(panel, "RSS"),
    }
}

fn render_articles(panel: &PanelInstance, list: &ListState, store: &DemoStore) -> PanelView {
    let (rows, tags) = articles_list_source(&list.filter_text, store);
    let view_model = list.project(&rows, &tags);

    let mut stats = vec![InlineStat {
        label: "unseen".into(),
        value: store.rss.total_unseen.to_string(),
        tone: if store.rss.total_unseen > 0 {
            Tone::Signal
        } else {
            Tone::Neutral
        },
    }];
    if store.rss.refreshing {
        stats.push(InlineStat {
            label: "sync".into(),
            value: "refreshing…".into(),
            tone: Tone::Neutral,
        });
    }

    let mut bricks = vec![Brick::Header {
        eyebrow: None,
        title: "RSS".into(),
        stats,
    }];

    let mut actions = Vec::new();
    if store.rss.feeds.is_empty() {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(Tone::Neutral),
            content: "No subscriptions yet. Press A to add a feed or website URL, or O to import an OPML file.".into(),
        }]));
        actions.push(PanelAction::new("rss.feeds.add", "Add Feed").shortcut("a"));
        actions.push(PanelAction::new("rss.feeds.import", "Import OPML").shortcut("o"));
        actions.push(PanelAction::new("rss.open_feeds", "Feeds").shortcut("f"));
    } else {
        bricks.push(Brick::ListView(view_model.clone()));
        // Single-article actions (`o` Show Original, `u` Mark Read/Unread, `⇧F` Feed, `y` Play/Pause)
        // live on the `rss.article` preview panel (zero footer duplication, matching Mail Inbox).
        // Show batch read/unread actions here ONLY during multiselection.
        if !list.marks.is_empty() {
            let target_keys = list.action_target_keys(&rows, &tags);
            let unseen_targets = target_keys
                .iter()
                .filter(|k| store.rss.find_article(k).is_some_and(|a| !a.seen))
                .count();
            let any_seen = target_keys
                .iter()
                .any(|k| store.rss.find_article(k).is_some_and(|a| a.seen));
            if unseen_targets > 0 {
                let label = if target_keys.len() > 1 {
                    format!("Mark {} Read", unseen_targets)
                } else {
                    "Mark Read".into()
                };
                actions.push(PanelAction::new("rss.mark_read", label).shortcut("r"));
            }
            if !target_keys.is_empty() {
                let label = if any_seen {
                    if target_keys.len() > 1 {
                        format!("Mark {} Unread", target_keys.len())
                    } else {
                        "Mark Unread".into()
                    }
                } else if target_keys.len() > 1 {
                    format!("Toggle Read ({})", target_keys.len())
                } else {
                    "Toggle Unread".into()
                };
                actions.push(PanelAction::new("rss.toggle_unread", label).shortcut("u"));
            }
        }
        actions.push(PanelAction::new("rss.open_feeds", "Feeds").shortcut("f"));
        actions.push(PanelAction::new("rss.refresh", "Refresh").shortcut("⇧R"));
    }

    let filter_note = if list.filter_text.trim().is_empty() {
        "All cached articles (archive)".to_string()
    } else {
        format!("Filter: {}", list.filter_text.trim())
    };
    let sql = SqlQuery {
        name: format!("RSS reading queue · {filter_note}"),
        sql: "SELECT a.id, a.feed_id, COALESCE(NULLIF(s.fetched_title,''), NULLIF(f.title,''), f.url) AS feed_title, a.title, a.author, a.published_ms, a.seen, a.url FROM rss_articles a JOIN rss_feeds f ON f.id = a.feed_id LEFT JOIN rss_feed_state s ON s.feed_id = f.id WHERE f.subscribed = 1 ORDER BY a.published_ms ASC, a.id ASC LIMIT 50;".into(),
        rows_returned: view_model.rows.len(),
    };

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "RSS".into(),
        eyebrow: "RSS".into(),
        title: "RSS".into(),
        about: "Oldest-first RSS reading queue. Defaults to @unseen; clear the filter for the full archive. Supports @seen, @feed:, @feed_id:, @author:, @date:, and FTS5 body search.".into(),
        max_width: panel.max_width,
        document: UiDocument { bricks },
        actions,
        sql_queries: vec![sql],
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}

fn render_article(
    panel: &PanelInstance,
    article_id: &str,
    unavailable: bool,
    store: &DemoStore,
) -> PanelView {
    if unavailable {
        return PanelView {
            id: panel.id,
            key: panel.key.clone(),
            kind_label: "RSS".into(),
            eyebrow: "RSS".into(),
            title: "Article".into(),
            about: "RSS article reader".into(),
            max_width: panel.max_width,
            document: UiDocument {
                bricks: vec![
                    Brick::Header {
                        eyebrow: None,
                        title: "Article unavailable".into(),
                        stats: Vec::new(),
                    },
                    Brick::Text(vec![TextRunBlock {
                        kind: TextKind::Callout(Tone::Neutral),
                        content: "This article is unavailable — its feed may have been removed.".into(),
                    }]),
                ],
            },
            actions: vec![PanelAction::new("rss.open_feeds", "Feeds").shortcut("f")],
            sql_queries: Vec::new(),
            supports_local_undo: false,
            is_editable: false,
            custom_panel_generation: 0,
        };
    }

    let detail = store.rss_article_cache.get(article_id);
    let summary = store.rss.articles.iter().find(|a| a.id == article_id);

    let (title, feed_id, feed_title, author, published_ms, url, seen) = match (detail, summary) {
        (Some(d), _) => (
            d.title.clone(),
            d.feed_id.clone(),
            d.feed_title.clone(),
            d.author.clone(),
            d.published_ms,
            d.url.clone(),
            d.seen,
        ),
        (None, Some(s)) => (
            s.title.clone(),
            s.feed_id.clone(),
            s.feed_title.clone(),
            s.author.clone(),
            s.published_ms,
            s.url.clone(),
            s.seen,
        ),
        (None, None) => {
            return PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "RSS".into(),
                eyebrow: "RSS".into(),
                title: "Loading…".into(),
                about: "Loading RSS article".into(),
                max_width: panel.max_width,
                document: UiDocument {
                    bricks: vec![Brick::Header {
                        eyebrow: None,
                        title: "Loading article…".into(),
                        stats: Vec::new(),
                    }],
                },
                actions: Vec::new(),
                sql_queries: Vec::new(),
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            };
        }
    };

    let mut stats = Vec::new();
    if !seen {
        stats.push(InlineStat {
            label: "state".into(),
            value: "unread".into(),
            tone: Tone::Signal,
        });
    }

    let mut meta = vec![MetaEntry {
        key: "Feed".into(),
        value: feed_title.clone(),
        link: Some(NavTarget::new(
            "rss.articles",
            format!("@unseen @feed_id:{feed_id}"),
            feed_title.clone(),
        )),
    }];
    if !author.is_empty() {
        meta.push(MetaEntry {
            key: "Author".into(),
            value: author.clone(),
            link: None,
        });
    }
    meta.push(MetaEntry {
        key: "Published".into(),
        value: format_full_date_utc(published_ms),
        link: None,
    });
    if let Some(host) = extract_host_display(&url) {
        meta.push(MetaEntry {
            key: "Source".into(),
            value: host,
            link: None,
        });
    }

    let mut bricks = vec![
        Brick::Header {
            eyebrow: None,
            title: title.clone(),
            stats,
        },
        Brick::Meta(meta),
    ];

    let mut has_media = false;
    if let Some(d) = detail {
        let doc = d.original_doc.as_ref().unwrap_or(&d.reader_doc);
        has_media = doc_contains_media(&doc.blocks);
        if d.has_body && !doc.blocks.is_empty() {
            bricks.push(Brick::RichDocument(doc.clone()));
        } else {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Callout(Tone::Neutral),
                content: if url.is_empty() {
                    "This feed entry has no article body.".into()
                } else {
                    "This feed has no article text. Press O to read the original on the web.".into()
                },
            }]));
        }
    } else if let Some(s) = summary
        && !s.snippet.is_empty()
    {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Body,
            content: s.snippet.clone(),
        }]));
    }

    let mut actions = Vec::new();
    if !url.is_empty() {
        actions.push(
            PanelAction::new("rss.article.open_original", "Show Original")
                .shortcut("o")
                .preview_shortcut("o"),
        );
    }
    actions.push(
        PanelAction::new(
            "rss.article.toggle_unread",
            if seen { "Mark Unread" } else { "Mark Read" },
        )
        .shortcut("u")
        .preview_shortcut("u"),
    );
    actions.push(
        PanelAction::new("rss.article.open_feed", "Feed")
            .shortcut("f")
            .preview_shortcut("⇧F"),
    );
    if has_media {
        actions.push(
            PanelAction::new("rss.article.toggle_media", "Play / Pause")
                .shortcut("y")
                .preview_shortcut("y"),
        );
    }

    let sql = SqlQuery {
        name: format!("RSS article {}", &article_id[..article_id.len().min(12)]),
        sql: format!(
            "SELECT id, feed_id, title, author, url, published_ms, seen, body_text FROM rss_articles WHERE id = '{}';",
            sql_escape(article_id)
        ),
        rows_returned: 1,
    };

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "RSS".into(),
        eyebrow: "RSS".into(),
        title,
        about: format!(
            "RSS article from {feed_title}. Cached full content or summary rendered natively in original layout. Press O to open original, U to toggle unread."
        ),
        max_width: panel.max_width,
        document: UiDocument { bricks },
        actions,
        sql_queries: vec![sql],
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}

fn render_feeds(panel: &PanelInstance, list: &ListState, store: &DemoStore) -> PanelView {
    let (rows, tags) = feeds_list_source(store);
    let view_model = list.project(&rows, &tags);
    let failed_count = store
        .rss
        .feeds
        .iter()
        .filter(|f| !f.error.trim().is_empty())
        .count();

    let mut stats = vec![InlineStat {
        label: "feeds".into(),
        value: store.rss.feeds.len().to_string(),
        tone: Tone::Neutral,
    }];
    if failed_count > 0 {
        stats.push(InlineStat {
            label: "failed".into(),
            value: failed_count.to_string(),
            tone: Tone::Alert,
        });
    }
    if store.rss.refreshing {
        stats.push(InlineStat {
            label: "sync".into(),
            value: "refreshing…".into(),
            tone: Tone::Neutral,
        });
    }

    let target_keys = list.action_target_keys(&rows, &tags);
    let mut actions = vec![
        PanelAction::new("rss.feeds.add", "Add Feed").shortcut("a"),
        PanelAction::new("rss.feeds.import", "Import OPML").shortcut("o"),
        PanelAction::new(
            "rss.feeds.refresh",
            if list.marks.is_empty() {
                "Refresh".into()
            } else {
                format!("Refresh {}", target_keys.len())
            },
        )
        .shortcut("r"),
        PanelAction::new("rss.feeds.articles", "Articles").shortcut("c"),
    ];
    if !target_keys.is_empty() {
        let label = if target_keys.len() > 1 {
            format!("Unsubscribe {}", target_keys.len())
        } else {
            "Unsubscribe".into()
        };
        actions.push(
            PanelAction::new("rss.feeds.unsubscribe", label)
                .shortcut("d")
                .tone(Tone::Alert),
        );
    }

    let sql = SqlQuery {
        name: "Subscribed RSS feeds".into(),
        sql: "SELECT f.id, f.url, COALESCE(NULLIF(s.fetched_title,''), NULLIF(f.title,''), f.url) AS title, s.checked_ms, s.error FROM rss_feeds f LEFT JOIN rss_feed_state s ON s.feed_id = f.id WHERE f.subscribed = 1 ORDER BY title COLLATE NOCASE ASC;".into(),
        rows_returned: view_model.rows.len(),
    };

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "RSS".into(),
        eyebrow: "RSS".into(),
        title: "Feeds".into(),
        about: "Subscribed RSS, Atom, and JSON feeds with unseen counts and refresh errors. Filter with @failed. Unsubscribing retains cache and offers a 10s Undo alert.".into(),
        max_width: panel.max_width,
        document: UiDocument {
            bricks: vec![
                Brick::Header {
                    eyebrow: None,
                    title: "Feeds".into(),
                    stats,
                },
                Brick::ListView(view_model),
            ],
        },
        actions,
        sql_queries: vec![sql],
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_add_feed(
    panel: &PanelInstance,
    url_input: &str,
    status: &str,
    error: &str,
    submitted: bool,
    choices: &[RssDiscoveredFeed],
    choices_list: &ListState,
) -> PanelView {
    let mut bricks = vec![
        Brick::Header {
            eyebrow: None,
            title: "Add Feed".into(),
            stats: if submitted {
                vec![InlineStat {
                    label: "status".into(),
                    value: "checking…".into(),
                    tone: Tone::Neutral,
                }]
            } else {
                Vec::new()
            },
        },
        Brick::Form(vec![FormField::TextLine {
            id: "url".into(),
            label: "Feed or Site URL".into(),
            value: url_input.to_string(),
            placeholder: "https://grumpy.website or direct RSS/Atom/JSON URL".into(),
            secret: false,
            read_only: false,
            suggestions: Vec::new(),
        }]),
    ];

    if !error.is_empty() {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(Tone::Alert),
            content: error.to_string(),
        }]));
    } else if !status.is_empty() {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(Tone::Neutral),
            content: status.to_string(),
        }]));
    }

    let mut actions = vec![
        PanelAction::new("rss.add_feed.submit", "Subscribe").shortcut("s"),
        PanelAction::new("rss.open_feeds", "Feeds").shortcut("f"),
    ];

    if !choices.is_empty() {
        let (rows, tags) = discovery_choices_list_source(choices);
        let vm = choices_list.project(&rows, &tags);
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Subheading,
            content: format!("Discovered {} feeds — pick one to subscribe:", choices.len()),
        }]));
        bricks.push(Brick::ListView(vm));
        actions.insert(
            0,
            PanelAction::new("rss.add_feed.pick", "Subscribe Selected").shortcut("⏎"),
        );
    }

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "RSS".into(),
        eyebrow: "RSS".into(),
        title: "Add Feed".into(),
        about: "Subscribe to an RSS, Atom, or JSON Feed URL, or paste a website URL to auto-discover its alternate feed links.".into(),
        max_width: panel.max_width,
        document: UiDocument { bricks },
        actions,
        sql_queries: Vec::new(),
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}

fn render_import(
    panel: &PanelInstance,
    input: &str,
    status: &str,
    error: &str,
    submitted: bool,
) -> PanelView {
    let mut bricks = vec![
        Brick::Header {
            eyebrow: None,
            title: "Import OPML".into(),
            stats: if submitted {
                vec![InlineStat {
                    label: "status".into(),
                    value: "importing…".into(),
                    tone: Tone::Neutral,
                }]
            } else {
                Vec::new()
            },
        },
        Brick::Form(vec![FormField::TextLine {
            id: "input".into(),
            label: "OPML Path or XML".into(),
            value: input.to_string(),
            placeholder: "~/Downloads/feeds.opml or paste <opml>…</opml>".into(),
            secret: false,
            read_only: false,
            suggestions: Vec::new(),
        }]),
    ];

    if !error.is_empty() {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(Tone::Alert),
            content: error.to_string(),
        }]));
    } else if !status.is_empty() {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(Tone::Neutral),
            content: status.to_string(),
        }]));
    } else {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Body,
            content: "Nested folders are flattened, duplicates and invalid URLs are skipped, and existing read state is preserved.".into(),
        }]));
    }

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "RSS".into(),
        eyebrow: "RSS".into(),
        title: "Import OPML".into(),
        about: "Import RSS/Atom/JSON subscriptions from a local OPML file path or pasted OPML XML text (<= 2 MiB). Offers a 10s Undo alert.".into(),
        max_width: panel.max_width,
        document: UiDocument { bricks },
        actions: vec![
            PanelAction::new("rss.import.submit", "Import").shortcut("o"),
            PanelAction::new("rss.open_feeds", "Feeds").shortcut("f"),
        ],
        sql_queries: Vec::new(),
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}

pub(super) fn execute_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
) -> ActionOutcome {
    match action_id {
        "rss.open_feeds" => {
            return ActionOutcome::open_child(NavTarget::new("rss.feeds", "", "Feeds"), false);
        }
        "rss.feeds.add" => {
            return ActionOutcome::open_child(NavTarget::new("rss.add_feed", "", "Add Feed"), false);
        }
        "rss.feeds.import" => {
            return ActionOutcome::open_child(NavTarget::new("rss.import", "", "Import OPML"), false);
        }
        "rss.feeds.articles" => {
            return ActionOutcome::open_child(NavTarget::new("rss.articles", "", "RSS"), false);
        }
        _ => {}
    }

    let panel_id = panel.id;
    match &mut panel.state {
        PanelState::RssArticles { list, .. } => match action_id {
            "rss.mark_read" | "rss.toggle_unread" => {
                let (rows, tags) = articles_list_source(&list.filter_text, store);
                let target_keys = list.action_target_keys(&rows, &tags);
                if target_keys.is_empty() {
                    return ActionOutcome::none();
                }
                let next_seen = if action_id == "rss.mark_read" {
                    true
                } else {
                    // Toggle: if ANY target is seen, mark all unseen; otherwise mark all seen.
                    !target_keys
                        .iter()
                        .any(|k| store.rss.find_article(k).is_some_and(|a| a.seen))
                };
                let is_batch = !list.marks.is_empty();
                if !is_batch {
                    list.retain_cursor_for(&rows, &tags);
                }
                let mut changed_ids = Vec::new();
                let mut changed_feeds = Vec::new();
                for k in &target_keys {
                    let mut feed_for_k: Option<String> = None;
                    let mut flipped = false;
                    if let Some(a) = store.rss.articles.iter_mut().find(|a| a.id == *k)
                        && a.seen != next_seen
                    {
                        a.seen = next_seen;
                        flipped = true;
                        feed_for_k = Some(a.feed_id.clone());
                    }
                    for slice in store.rss.articles_by_filter.values_mut() {
                        if let Some(a) = slice.iter_mut().find(|a| a.id == *k)
                            && a.seen != next_seen
                        {
                            a.seen = next_seen;
                            flipped = true;
                            if feed_for_k.is_none() {
                                feed_for_k = Some(a.feed_id.clone());
                            }
                        }
                    }
                    if let Some(d) = store.rss_article_cache.get_mut(k)
                        && d.seen != next_seen
                    {
                        d.seen = next_seen;
                        flipped = true;
                        if feed_for_k.is_none() {
                            feed_for_k = Some(d.feed_id.clone());
                        }
                    }
                    if flipped {
                        changed_ids.push(k.clone());
                        if let Some(fid) = feed_for_k {
                            changed_feeds.push(fid);
                        }
                    }
                }
                if !changed_feeds.is_empty() {
                    let delta = if next_seen { -1 } else { 1 };
                    for fid in &changed_feeds {
                        adjust_rss_unseen_delta(store, fid, delta);
                    }
                }
                recompute_rss_unseen_counts(store);
                if changed_ids.is_empty() {
                    return ActionOutcome::none();
                }
                let mut outcome = ActionOutcome::none();
                if is_batch {
                    if !filter_seen_requirement_matches(&list.filter_text, next_seen) {
                        // All marked targets are hidden by the active filter (e.g. marking seen under
                        // `@unseen`): pass `target_keys` (including any already-seen retained cursor row)
                        // so cursor advances cleanly past the entire selection!
                        let next_target = list.advance_past_removed(&target_keys, &rows, &tags);
                        list.clear_marks();
                        outcome.effect_action = ActionEffect::AdvancePreview(next_target);
                    } else {
                        list.clear_marks();
                    }
                }
                if store.rss_live_mode {
                    outcome.emitted.push(Effect::RssMarkSeen {
                        article_ids: changed_ids,
                        seen: next_seen,
                    });
                }
                outcome
            }
            "rss.refresh" => ActionOutcome::none().with_effect(Effect::RssRefresh { feed_ids: None }),
            _ => ActionOutcome::none(),
        },
        PanelState::RssArticle { article_id, .. } => match action_id {
            "rss.article.open_original" => {
                let url = store
                    .rss_article_cache
                    .get(article_id)
                    .map(|d| d.url.clone())
                    .or_else(|| {
                        store
                            .rss
                            .articles
                            .iter()
                            .find(|a| a.id == *article_id)
                            .map(|a| a.url.clone())
                    })
                    .unwrap_or_default();
                if url.is_empty() {
                    ActionOutcome::none()
                } else {
                    ActionOutcome::none().with_effect(Effect::OpenUrl { url })
                }
            }
            "rss.article.toggle_unread" => {
                let cur_seen = store
                    .rss_article_cache
                    .get(article_id)
                    .map(|d| d.seen)
                    .or_else(|| store.rss.find_article(article_id).map(|a| a.seen))
                    .unwrap_or(true);
                let next_seen = !cur_seen;
                let mut feed_id_for_delta = None;
                if let Some(a) = store.rss.articles.iter_mut().find(|a| a.id == *article_id) {
                    a.seen = next_seen;
                    feed_id_for_delta = Some(a.feed_id.clone());
                }
                for slice in store.rss.articles_by_filter.values_mut() {
                    if let Some(a) = slice.iter_mut().find(|a| a.id == *article_id) {
                        a.seen = next_seen;
                        if feed_id_for_delta.is_none() {
                            feed_id_for_delta = Some(a.feed_id.clone());
                        }
                    }
                }
                if let Some(d) = store.rss_article_cache.get_mut(article_id) {
                    d.seen = next_seen;
                    if feed_id_for_delta.is_none() {
                        feed_id_for_delta = Some(d.feed_id.clone());
                    }
                }
                if let Some(fid) = feed_id_for_delta {
                    adjust_rss_unseen_delta(store, &fid, if next_seen { -1 } else { 1 });
                }
                recompute_rss_unseen_counts(store);
                let mut outcome = ActionOutcome::item_mutated(article_id.clone());
                if store.rss_live_mode {
                    outcome.emitted.push(Effect::RssMarkSeen {
                        article_ids: vec![article_id.clone()],
                        seen: next_seen,
                    });
                }
                outcome
            }
            "rss.article.open_feed" => {
                let feed_info = store
                    .rss_article_cache
                    .get(article_id)
                    .map(|d| (d.feed_id.clone(), d.feed_title.clone()))
                    .or_else(|| {
                        store
                            .rss
                            .articles
                            .iter()
                            .find(|a| a.id == *article_id)
                            .map(|a| (a.feed_id.clone(), a.feed_title.clone()))
                    });
                if let Some((fid, ftitle)) = feed_info {
                    ActionOutcome::open_child(
                        NavTarget::new("rss.articles", format!("@unseen @feed_id:{fid}"), ftitle),
                        false,
                    )
                } else {
                    ActionOutcome::none()
                }
            }
            _ => ActionOutcome::none(),
        },
        PanelState::RssFeeds { list } => match action_id {
            "rss.feeds.refresh" => {
                let (rows, tags) = feeds_list_source(store);
                let feed_ids = if list.marks.is_empty() {
                    None
                } else {
                    let keys = list.action_target_keys(&rows, &tags);
                    list.clear_marks();
                    Some(keys)
                };
                ActionOutcome::none().with_effect(Effect::RssRefresh { feed_ids })
            }
            "rss.feeds.unsubscribe" => {
                let (rows, tags) = feeds_list_source(store);
                let target_keys = list.action_target_keys(&rows, &tags);
                if target_keys.is_empty() {
                    return ActionOutcome::none();
                }
                let next_target = list.advance_past_removed(&target_keys, &rows, &tags);
                list.clear_marks();
                let removed_unseen: u64 = store
                    .rss
                    .feeds
                    .iter()
                    .filter(|f| target_keys.iter().any(|k| k == &f.id))
                    .map(|f| f.unseen_count)
                    .sum();
                store
                    .rss
                    .feeds
                    .retain(|f| !target_keys.iter().any(|k| k == &f.id));
                store
                    .rss
                    .articles
                    .retain(|a| !target_keys.iter().any(|k| k == &a.feed_id));
                for slice in store.rss.articles_by_filter.values_mut() {
                    slice.retain(|a| !target_keys.iter().any(|k| k == &a.feed_id));
                }
                store
                    .rss_article_cache
                    .retain(|_, d| !target_keys.iter().any(|k| k == &d.feed_id));
                if store.rss_live_mode {
                    store.rss.total_unseen = store.rss.total_unseen.saturating_sub(removed_unseen);
                }
                recompute_rss_unseen_counts(store);
                ActionOutcome {
                    effect_action: ActionEffect::AdvancePreview(next_target),
                    emitted: vec![Effect::RssSetFeedsSubscribed {
                        feed_ids: target_keys,
                        subscribed: false,
                    }],
                }
            }
            _ => ActionOutcome::none(),
        },
        PanelState::RssAddFeed {
            url_input,
            status,
            error,
            submitted,
            choices,
            choices_list,
        } => match action_id {
            "rss.add_feed.submit" => {
                let trimmed = url_input.trim().to_string();
                if trimmed.is_empty() {
                    *error = "Enter a feed or site URL (https://…)".into();
                    return ActionOutcome::none();
                }
                error.clear();
                choices.clear();
                *status = "Checking URL…".into();
                *submitted = true;
                ActionOutcome::none().with_effect(Effect::RssSubscribe {
                    panel_id: Some(panel_id),
                    raw_url: trimmed,
                })
            }
            "rss.add_feed.pick" => {
                let (rows, tags) = discovery_choices_list_source(choices);
                let keys = choices_list.action_target_keys(&rows, &tags);
                let Some(chosen_url) = keys.into_iter().next() else {
                    return ActionOutcome::none();
                };
                error.clear();
                *status = format!("Subscribing to {chosen_url}…");
                *submitted = true;
                ActionOutcome::none().with_effect(Effect::RssSubscribe {
                    panel_id: Some(panel_id),
                    raw_url: chosen_url,
                })
            }
            _ => ActionOutcome::none(),
        },
        PanelState::RssImport {
            input,
            status,
            error,
            submitted,
        } => match action_id {
            "rss.import.submit" => {
                let trimmed = input.trim().to_string();
                if trimmed.is_empty() {
                    *error = "Enter an OPML file path or paste OPML XML".into();
                    return ActionOutcome::none();
                }
                error.clear();
                *status = "Importing OPML…".into();
                *submitted = true;
                ActionOutcome::none().with_effect(Effect::RssImportOpml {
                    panel_id: Some(panel_id),
                    input: trimmed,
                })
            }
            _ => ActionOutcome::none(),
        },
        _ => ActionOutcome::none(),
    }
}

pub(crate) fn adjust_rss_unseen_delta(store: &mut DemoStore, feed_id: &str, delta: i64) {
    if !store.rss_live_mode || delta == 0 {
        return;
    }
    if let Some(feed) = store.rss.feeds.iter_mut().find(|f| f.id == feed_id) {
        if delta < 0 {
            feed.unseen_count = feed.unseen_count.saturating_sub((-delta) as u64);
        } else {
            feed.unseen_count = feed.unseen_count.saturating_add(delta as u64);
        }
    }
    if delta < 0 {
        store.rss.total_unseen = store.rss.total_unseen.saturating_sub((-delta) as u64);
    } else {
        store.rss.total_unseen = store.rss.total_unseen.saturating_add(delta as u64);
    }
}

pub(crate) fn recompute_rss_unseen_counts(store: &mut DemoStore) {
    let mut total = 0u64;
    for feed in &mut store.rss.feeds {
        let count = store
            .rss
            .articles
            .iter()
            .filter(|a| a.feed_id == feed.id && !a.seen)
            .count() as u64;
        if !store.rss_live_mode {
            feed.unseen_count = count;
        }
        total += feed.unseen_count;
    }
    if !store.rss_live_mode {
        store.rss.total_unseen = total;
    }
}

fn doc_contains_media(blocks: &[DocBlock]) -> bool {
    for b in blocks {
        match b {
            DocBlock::Media { .. } => return true,
            DocBlock::Quote { blocks, .. } | DocBlock::Card { blocks, .. }
                if doc_contains_media(blocks) =>
            {
                return true;
            }
            DocBlock::List { items, .. } if items.iter().any(|it| doc_contains_media(it)) => {
                return true;
            }
            DocBlock::Columns { cols } if cols.iter().any(|col| doc_contains_media(col)) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn extract_host_display(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?.trim();
    (!host.is_empty()).then(|| host.to_string())
}

/// Converts Unix milliseconds into civil `(year, month, day, hour, minute)` in UTC (pure Rust, zero chrono dep).
fn unix_ms_to_utc(ms: i64) -> (i64, u32, u32, u32, u32) {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = (rem / 3600) as u32;
    let minute = ((rem % 3600) / 60) as u32;

    // Howard Hinnant civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d, hour, minute)
}

fn month_abbr(m: u32) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "???",
    }
}

pub(crate) fn format_iso_day(ms: i64) -> String {
    let (y, m, d, _, _) = unix_ms_to_utc(ms);
    format!("{y:04}-{m:02}-{d:02}")
}

fn format_compact_date(ms: i64) -> String {
    let (y, m, d, _, _) = unix_ms_to_utc(ms);
    if y >= 2026 {
        format!("{} {d:02}", month_abbr(m))
    } else {
        format!("{y:04}-{m:02}-{d:02}")
    }
}

fn format_full_date_utc(ms: i64) -> String {
    let (y, m, d, h, min) = unix_ms_to_utc(ms);
    format!("{} {d:02}, {y:04} · {h:02}:{min:02} UTC", month_abbr(m))
}

/// Seeded demo RSS dataset (used only in non-live headless/demo mode; real stores start empty).
pub(super) fn seeded_demo_rss() -> (
    crate::rss_model::RssHydration,
    std::collections::HashMap<String, RssArticleDetail>,
) {
    let feeds = vec![
        RssFeedSummary {
            id: "demo-feed-notes".into(),
            url: "https://example.com/field-notes.xml".into(),
            title: "Field notes".into(),
            unseen_count: 2,
            checked_ms: Some(1_788_256_800_000),
            error: String::new(),
            refreshing: false,
        },
        RssFeedSummary {
            id: "demo-feed-workshop".into(),
            url: "https://example.com/workshop.atom".into(),
            title: "The workshop".into(),
            unseen_count: 3,
            checked_ms: Some(1_788_256_800_000),
            error: String::new(),
            refreshing: false,
        },
    ];

    let articles = vec![
        RssArticleSummary {
            id: "demo-art-1".into(),
            feed_id: "demo-feed-notes".into(),
            feed_title: "Field notes".into(),
            title: "Make room for reading".into(),
            url: "https://example.com/notes/reading".into(),
            author: "Alex Morgan".into(),
            published_ms: 1_787_904_000_000, // 2026-08-28
            local_date: String::new(),
            snippet: "Good reading starts with a little space. A quiet column, a useful typeface, and something worth your attention.".into(),
            seen: false,
        },
        RssArticleSummary {
            id: "demo-art-2".into(),
            feed_id: "demo-feed-workshop".into(),
            feed_title: "The workshop".into(),
            title: "Small tools, lasting habits".into(),
            url: "https://example.com/workshop/tools".into(),
            author: "Sam Chen".into(),
            published_ms: 1_787_997_600_000, // 2026-08-29
            local_date: String::new(),
            snippet: "The best tools leave room for the work itself.".into(),
            seen: false,
        },
        RssArticleSummary {
            id: "demo-art-3".into(),
            feed_id: "demo-feed-notes".into(),
            feed_title: "Field notes".into(),
            title: "A quieter morning".into(),
            url: "https://example.com/notes/morning".into(),
            author: "Alex Morgan".into(),
            published_ms: 1_788_080_400_000, // 2026-08-30
            local_date: String::new(),
            snippet: "A little room to think before the day gets busy.".into(),
            seen: false,
        },
        RssArticleSummary {
            id: "demo-art-4".into(),
            feed_id: "demo-feed-notes".into(),
            feed_title: "Field notes".into(),
            title: "Already on the bookshelf".into(),
            url: "https://example.com/notes/bookshelf".into(),
            author: "Alex Morgan".into(),
            published_ms: 1_788_170_400_000, // 2026-08-31
            local_date: String::new(),
            snippet: "An article you have already read. Clear @unseen to find it again.".into(),
            seen: true,
        },
        RssArticleSummary {
            id: "demo-art-5".into(),
            feed_id: "demo-feed-workshop".into(),
            feed_title: "The workshop".into(),
            title: "A clip and a caption".into(),
            url: "https://example.com/workshop/clip".into(),
            author: "Sam Chen".into(),
            published_ms: 1_788_253_200_000, // 2026-09-01 09:00
            local_date: String::new(),
            snippet: "On the left the menu item answers the pointer. On the right the hover follows it.".into(),
            seen: false,
        },
        RssArticleSummary {
            id: "demo-art-6".into(),
            feed_id: "demo-feed-workshop".into(),
            feed_title: "The workshop".into(),
            title: "An episode to listen to".into(),
            url: "https://example.com/workshop/episode".into(),
            author: "Sam Chen".into(),
            published_ms: 1_788_256_800_000, // 2026-09-01 10:00
            local_date: String::new(),
            snippet: "Forty minutes on why small tools last.".into(),
            seen: false,
        },
    ];

    let mut cache = std::collections::HashMap::new();
    cache.insert(
        "demo-art-1".into(),
        RssArticleDetail {
            id: "demo-art-1".into(),
            feed_id: "demo-feed-notes".into(),
            feed_title: "Field notes".into(),
            title: "Make room for reading".into(),
            url: "https://example.com/notes/reading".into(),
            author: "Alex Morgan".into(),
            published_ms: 1_787_904_000_000,
            seen: false,
            has_body: true,
            reader_doc: RichDoc {
                mode: DocMode::Original,
                fallback_note: None,
                blocks: vec![
                    DocBlock::Paragraph {
                        align: Align::Left,
                        truncate: false,
                        spans: vec![InlineSpan::plain(
                            "Good reading starts with a little space. A quiet column, a useful typeface, and something worth your attention.",
                        )],
                    },
                    DocBlock::Heading {
                        level: 2,
                        align: Align::Left,
                        spans: vec![InlineSpan::plain("One article at a time")],
                    },
                    DocBlock::Paragraph {
                        align: Align::Left,
                        truncate: false,
                        spans: vec![InlineSpan::plain(
                            "Let the oldest story lead. New stories can wait their turn while you finish the thought in front of you.",
                        )],
                    },
                ],
            },
            original_doc: None,
        },
    );
    cache.insert(
        "demo-art-5".into(),
        RssArticleDetail {
            id: "demo-art-5".into(),
            feed_id: "demo-feed-workshop".into(),
            feed_title: "The workshop".into(),
            title: "A clip and a caption".into(),
            url: "https://example.com/workshop/clip".into(),
            author: "Sam Chen".into(),
            published_ms: 1_788_253_200_000,
            seen: false,
            has_body: true,
            reader_doc: RichDoc {
                mode: DocMode::Original,
                fallback_note: None,
                blocks: vec![
                    DocBlock::Media {
                        media_id: "demo-clip-0".into(),
                        kind: MediaKind::Video,
                        src_url: "https://example.com/workshop/media/hover.mp4".into(),
                        mime_type: Some("video/mp4".into()),
                        poster_hash: None,
                        poster_url: None,
                        poster_local_path: None,
                        width: Some(480),
                        height: Some(270),
                        autoplay: false,
                        muted: false,
                        looping: false,
                        fallback_label: "Open video ↗".into(),
                    },
                    DocBlock::Paragraph {
                        align: Align::Left,
                        truncate: false,
                        spans: vec![InlineSpan::plain(
                            "On the left the menu item answers the pointer. On the right the hover follows it.",
                        )],
                    },
                ],
            },
            original_doc: None,
        },
    );
    cache.insert(
        "demo-art-6".into(),
        RssArticleDetail {
            id: "demo-art-6".into(),
            feed_id: "demo-feed-workshop".into(),
            feed_title: "The workshop".into(),
            title: "An episode to listen to".into(),
            url: "https://example.com/workshop/episode".into(),
            author: "Sam Chen".into(),
            published_ms: 1_788_256_800_000,
            seen: false,
            has_body: true,
            reader_doc: RichDoc {
                mode: DocMode::Original,
                fallback_note: None,
                blocks: vec![
                    DocBlock::Paragraph {
                        align: Align::Left,
                        truncate: false,
                        spans: vec![InlineSpan::plain("Forty minutes on why small tools last.")],
                    },
                    DocBlock::Media {
                        media_id: "demo-audio-0".into(),
                        kind: MediaKind::Audio,
                        src_url: "https://example.com/workshop/media/episode.mp3".into(),
                        mime_type: Some("audio/mpeg".into()),
                        poster_hash: None,
                        poster_url: None,
                        poster_local_path: None,
                        width: None,
                        height: None,
                        autoplay: false,
                        muted: false,
                        looping: false,
                        fallback_label: "Open audio ↗".into(),
                    },
                ],
            },
            original_doc: None,
        },
    );
    for a in &articles {
        cache.entry(a.id.clone()).or_insert_with(|| RssArticleDetail {
            id: a.id.clone(),
            feed_id: a.feed_id.clone(),
            feed_title: a.feed_title.clone(),
            title: a.title.clone(),
            url: a.url.clone(),
            author: a.author.clone(),
            published_ms: a.published_ms,
            seen: a.seen,
            has_body: true,
            reader_doc: RichDoc::plain_text(&a.snippet),
            original_doc: None,
        });
    }

    let hydration = crate::rss_model::RssHydration {
        feeds,
        articles,
        articles_by_filter: std::collections::BTreeMap::new(),
        total_unseen: 5,
        active_filter: "@unseen".into(),
        persisted_filter: "@unseen".into(),
        refreshing: false,
        authors: vec!["Alex Morgan".into(), "Sam Chen".into()],
        db_rev: 1,
    };

    (hydration, cache)
}
