//! Background RSS engine: single sequential `RefreshWorker`, site URL auto-discovery,
//! OPML import, remote image/poster prefetch queue, FIFO write fence, and Agent actions.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use reqwest::Client;
use serde_json::{Value, json};
use superapp_core::rss_model::{
    RssArticleDetail, RssDiscoveredFeed, RssHydration, RssImportResult, normalize_rss_filter_key,
};
use superapp_core::{Effect, PanelId};
use superapp_rich_html::html::url_hash;
#[cfg(feature = "test-harness")]
use superapp_rich_html::images::MediaHostOverrides;
use superapp_rich_html::images::ImageFetchOutcome;
use superapp_storage::unified_db_path;
use tokio::runtime::Runtime;
use tokio::sync::{Notify, Semaphore, mpsc, oneshot};

use crate::db::{DEFAULT_ARTICLES_FILTER, RssDb};
use crate::discover::discover_feeds_from_html;
use crate::opml::{load_opml_input, parse_opml};
use crate::parse::{
    MAX_FEED_BYTES, canonical_feed_url, initial_title, normalize_user_input_url, parse_feed,
};

pub const REFRESH_INTERVAL_MS: i64 = 15 * 60 * 1000;
const STORE_RETRY_SECS: u64 = 30;
const MAX_REDIRECTS: usize = 5;
const HTTP_TIMEOUT_SECS: u64 = 30;
const MAX_CONCURRENT_IMAGES: usize = 6;

#[derive(Clone)]
pub struct RssEngineConfig {
    pub data_dir: PathBuf,
    /// When `false` (default in unit tests if desired), disables automatic background refresh timer
    /// until explicitly kicked. Production sets `true`.
    pub enable_background_refresh: bool,
    #[cfg(feature = "test-harness")]
    pub media_host_overrides: Option<MediaHostOverrides>,
}

impl RssEngineConfig {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            enable_background_refresh: true,
            #[cfg(feature = "test-harness")]
            media_host_overrides: None,
        }
    }

    pub fn macos_default() -> Self {
        let base = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("Library")
            .join("Application Support")
            .join("dev.superapp.v2");
        Self::new(base)
    }
}

/// Asynchronous events emitted by `RssEngine` back to the host UI shell (`desktop` / `android-jni`).
#[derive(Clone, Debug)]
pub enum RssEvent {
    Hydrated(RssHydration),
    ArticleLoaded {
        detail: RssArticleDetail,
    },
    ArticleMissing {
        article_id: String,
    },
    Subscribed {
        panel_id: Option<PanelId>,
        feed_id: String,
        title: String,
        url: String,
        article_count: usize,
    },
    DiscoveryChoices {
        panel_id: Option<PanelId>,
        input_url: String,
        candidates: Vec<RssDiscoveredFeed>,
    },
    SubscribeFailed {
        panel_id: Option<PanelId>,
        error: String,
    },
    OpmlImported {
        panel_id: Option<PanelId>,
        result: RssImportResult,
    },
    OpmlImportFailed {
        panel_id: Option<PanelId>,
        error: String,
    },
    EffectCompleted {
        effect_id: u64,
        detail: String,
    },
    EffectFailed {
        effect_id: u64,
        reason: String,
    },
}

enum PreparedSubscribe {
    Parsed {
        canon_url: String,
        title_hint: String,
        parsed: crate::parse::ParsedFeed,
        etag: String,
        last_modified: String,
    },
    Choices {
        input_url: String,
        candidates: Vec<RssDiscoveredFeed>,
    },
}

enum RssCmd {
    SyncOpenState {
        open_filters: Vec<String>,
        open_articles: Vec<String>,
    },
    QueryArticles {
        filter: String,
        persist_filter: bool,
    },
    LoadArticle {
        article_id: String,
    },
    MarkSeen {
        effect_id: Option<u64>,
        article_ids: Vec<String>,
        seen: bool,
    },
    Subscribe {
        effect_id: Option<u64>,
        panel_id: Option<PanelId>,
        raw_url: String,
    },
    CompleteSubscribe {
        effect_id: Option<u64>,
        panel_id: Option<PanelId>,
        outcome: Result<PreparedSubscribe, String>,
    },
    SetFeedsSubscribed {
        effect_id: Option<u64>,
        feed_ids: Vec<String>,
        subscribed: bool,
    },
    ImportOpml {
        effect_id: Option<u64>,
        panel_id: Option<PanelId>,
        input: String,
    },
    CompleteImportOpml {
        effect_id: Option<u64>,
        panel_id: Option<PanelId>,
        parsed: Result<crate::opml::OpmlDocument, String>,
    },
    Refresh {
        effect_id: Option<u64>,
        feed_ids: Option<Vec<String>>,
    },
    RemoteSyncApplied,
    ImageFinished {
        hash: String,
        failed: bool,
    },
    EmitHydration {
        reconcile_articles: bool,
    },
    Fence(oneshot::Sender<()>),
    AgentAction {
        name: String,
        args: Value,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    CompleteAgentSubscribe {
        outcome: Result<PreparedSubscribe, String>,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    Shutdown,
}

#[derive(Clone, Debug)]
enum FetchResponse {
    NotModified,
    Body {
        final_url: String,
        bytes: Vec<u8>,
        etag: String,
        last_modified: String,
        charset: Option<String>,
    },
}

type SyncDirtyCb = Arc<dyn Fn() + Send + Sync>;
type SyncDirtySlot = Arc<Mutex<Option<SyncDirtyCb>>>;

pub struct RssEngine {
    tx: mpsc::UnboundedSender<RssCmd>,
    events: Arc<Mutex<Vec<RssEvent>>>,
    refresh_kick: Arc<Notify>,
    shutdown: Arc<AtomicBool>,
    on_sync_dirty: SyncDirtySlot,
    db_path: PathBuf,
    _rt: Runtime,
}

impl RssEngine {
    pub fn start(
        config: RssEngineConfig,
        on_wake: Arc<dyn Fn() + Send + Sync>,
        on_sync_dirty: Option<SyncDirtyCb>,
    ) -> Result<Self, String> {
        let on_sync_dirty_slot: SyncDirtySlot = Arc::new(Mutex::new(on_sync_dirty));
        let sync_dirty_actor = Arc::clone(&on_sync_dirty_slot);
        let sync_dirty_agent_slot = Arc::clone(&on_sync_dirty_slot);
        let notify_sync_dirty = move || {
            if let Ok(guard) = sync_dirty_actor.lock()
                && let Some(ref cb) = *guard
            {
                cb();
            }
        };
        let db_path = unified_db_path(&config.data_dir);
        let images_dir = config.data_dir.join("cache").join("images");
        std::fs::create_dir_all(&images_dir)
            .map_err(|e| format!("failed to create RSS image cache dir: {e}"))?;

        // Run migration synchronously on startup so unified superapp.db always has RSS tables immediately.
        {
            let _ = RssDb::open(&db_path).map_err(|e| format!("failed to initialize RssDb: {e}"))?;
        }

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("superapp-rss")
            .enable_all()
            .build()
            .map_err(|e| format!("failed to start RSS runtime: {e}"))?;

        let (tx, mut rx) = mpsc::unbounded_channel::<RssCmd>();
        let events: Arc<Mutex<Vec<RssEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let refresh_kick = Arc::new(Notify::new());
        let shutdown = Arc::new(AtomicBool::new(false));
        let active_refresh_feed: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let db_rev = Arc::new(AtomicU64::new(1));

        let tx_worker = tx.clone();
        let events_actor = events.clone();
        let wake_actor = on_wake.clone();
        let kick_actor = refresh_kick.clone();
        let db_path_actor = db_path.clone();
        let images_dir_actor = images_dir.clone();
        let active_refresh_actor = active_refresh_feed.clone();
        let db_rev_actor = db_rev.clone();
        #[cfg(feature = "test-harness")]
        let overrides_actor = config.media_host_overrides.clone();

        // Spawn single serialized actor owning DB writes & hydration ordering (FIFO fence!).
        rt.spawn(async move {
            let db = match RssDb::open(&db_path_actor) {
                Ok(d) => Arc::new(Mutex::new(d)),
                Err(_) => return,
            };
            let initial_filter = db
                .lock()
                .ok()
                .and_then(|d| d.get_persisted_filter().ok())
                .unwrap_or_else(|| DEFAULT_ARTICLES_FILTER.to_string());
            let mut active_filter = normalize_rss_filter_key(&initial_filter);
            let mut open_filters: Vec<String> = vec![active_filter.clone()];
            let mut open_articles: HashSet<String> = HashSet::new();
            let mut failed_image_hashes: HashSet<String> = HashSet::new();
            let mut inflight_images: HashSet<String> = HashSet::new();
            let mut image_hash_waiters: HashMap<String, HashSet<String>> = HashMap::new();
            let mut article_pending_images: HashMap<String, HashSet<String>> = HashMap::new();
            let mut article_images_since_reload: HashMap<String, usize> = HashMap::new();
            let img_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_IMAGES));

            let emit = |ev: RssEvent| {
                if let Ok(mut q) = events_actor.lock() {
                    q.push(ev);
                }
                wake_actor();
            };

            let emit_hydration = |db: &Arc<Mutex<RssDb>>, filter: &str, open: &[String]| {
                let rev = db_rev_actor.fetch_add(1, Ordering::SeqCst) + 1;
                let cur_refresh = active_refresh_actor.lock().ok().and_then(|g| g.clone());
                if let Ok(d) = db.lock()
                    && let Ok(hyd) = d.load_hydration(filter, open, cur_refresh.as_deref(), rev)
                {
                    emit(RssEvent::Hydrated(hyd));
                }
            };

            let schedule_missing_images = |article_id: &str,
                                           missing_urls: Vec<String>,
                                           article_pending_images: &mut HashMap<String, HashSet<String>>,
                                           image_hash_waiters: &mut HashMap<String, HashSet<String>>,
                                           inflight_images: &mut HashSet<String>| {
                if missing_urls.is_empty() {
                    return;
                }
                let pending_entry = article_pending_images
                    .entry(article_id.to_string())
                    .or_default();
                for url in missing_urls {
                    let h = url_hash(&url);
                    pending_entry.insert(h.clone());
                    image_hash_waiters
                        .entry(h.clone())
                        .or_default()
                        .insert(article_id.to_string());
                    if !inflight_images.insert(h.clone()) {
                        continue;
                    }
                    let sem = img_sem.clone();
                    let dir = images_dir_actor.clone();
                    let tx_back = tx_worker.clone();
                    #[cfg(feature = "test-harness")]
                    let ov = overrides_actor.clone();
                    tokio::spawn(async move {
                        let _permit = sem.acquire_owned().await;
                        #[cfg(feature = "test-harness")]
                        let outcome = superapp_rich_html::images::fetch_and_cache_image_with_overrides(
                            &url,
                            &dir,
                            ov.as_ref(),
                        )
                        .await;
                        #[cfg(not(feature = "test-harness"))]
                        let outcome = superapp_rich_html::images::fetch_and_cache_image(&url, &dir).await;
                        let failed = !matches!(outcome, ImageFetchOutcome::Ready { .. });
                        let _ = tx_back.send(RssCmd::ImageFinished { hash: h, failed });
                    });
                }
            };

            let reconcile_open_articles = |db: &Arc<Mutex<RssDb>>,
                                           articles: &HashSet<String>,
                                           filter_ids: Option<&[String]>,
                                           failed_hashes: &HashSet<String>,
                                           article_pending_images: &mut HashMap<String, HashSet<String>>,
                                           image_hash_waiters: &mut HashMap<String, HashSet<String>>,
                                           inflight_images: &mut HashSet<String>| {
                let Ok(d) = db.lock() else {
                    return;
                };
                for aid in articles {
                    if let Some(ids) = filter_ids
                        && !ids.iter().any(|x| x == aid)
                    {
                        continue;
                    }
                    match d.load_article_detail(aid, &images_dir_actor, failed_hashes) {
                        Ok(Some((detail, missing_urls))) => {
                            emit(RssEvent::ArticleLoaded { detail });
                            schedule_missing_images(
                                aid,
                                missing_urls,
                                article_pending_images,
                                image_hash_waiters,
                                inflight_images,
                            );
                        }
                        Ok(None) => {
                            emit(RssEvent::ArticleMissing {
                                article_id: aid.clone(),
                            });
                        }
                        Err(_) => {}
                    }
                }
            };

            // Emit initial hydration immediately so UI knows persisted filter & existing feeds.
            emit_hydration(&db, &active_filter, &open_filters);

            while let Some(cmd) = rx.recv().await {
                match cmd {
                    RssCmd::SyncOpenState {
                        open_filters: next_filters,
                        open_articles: next_articles,
                    } => {
                        let mut norm_set: BTreeSet<String> = next_filters
                            .into_iter()
                            .map(|f| normalize_rss_filter_key(&f))
                            .collect();
                        if norm_set.is_empty() && !active_filter.is_empty() {
                            norm_set.insert(active_filter.clone());
                        } else if !norm_set.contains(&active_filter)
                            && let Some(first) = norm_set.iter().next()
                        {
                            active_filter = first.clone();
                        }
                        let normalized_filters: Vec<String> = norm_set.into_iter().collect();
                        let filters_changed = normalized_filters != open_filters;
                        open_filters = normalized_filters;

                        open_articles = next_articles.into_iter().collect();
                        article_pending_images.retain(|aid, _| open_articles.contains(aid));
                        article_images_since_reload.retain(|aid, _| open_articles.contains(aid));

                        if filters_changed {
                            emit_hydration(&db, &active_filter, &open_filters);
                        }
                    }
                    RssCmd::QueryArticles {
                        filter,
                        persist_filter,
                    } => {
                        let norm = normalize_rss_filter_key(&filter);
                        active_filter = norm.clone();
                        if !open_filters.iter().any(|f| f == &norm) {
                            open_filters.push(norm.clone());
                            open_filters.sort();
                        }
                        if persist_filter
                            && let Ok(d) = db.lock()
                        {
                            let _ = d.set_persisted_filter(&norm);
                        }
                        emit_hydration(&db, &active_filter, &open_filters);
                    }
                    RssCmd::LoadArticle { article_id } => {
                        open_articles.insert(article_id.clone());
                        let load_res = db.lock().map_err(|_| ()).and_then(|d| {
                            d.load_article_detail(
                                &article_id,
                                &images_dir_actor,
                                &failed_image_hashes,
                            )
                            .map_err(|_| ())
                        });
                        match load_res {
                            Ok(Some((detail, missing_urls))) => {
                                emit(RssEvent::ArticleLoaded { detail });
                                schedule_missing_images(
                                    &article_id,
                                    missing_urls,
                                    &mut article_pending_images,
                                    &mut image_hash_waiters,
                                    &mut inflight_images,
                                );
                            }
                            Ok(None) | Err(()) => {
                                emit(RssEvent::ArticleMissing { article_id });
                            }
                        }
                    }
                    RssCmd::ImageFinished { hash, failed } => {
                        inflight_images.remove(&hash);
                        if failed {
                            failed_image_hashes.insert(hash.clone());
                        }
                        let waiters = image_hash_waiters.remove(&hash).unwrap_or_default();
                        let mut to_reload: Vec<String> = Vec::new();
                        for aid in waiters {
                            if !open_articles.contains(&aid) {
                                continue;
                            }
                            let mut finished_all = true;
                            if let Some(pending) = article_pending_images.get_mut(&aid) {
                                pending.remove(&hash);
                                finished_all = pending.is_empty();
                                if finished_all {
                                    article_pending_images.remove(&aid);
                                }
                            }
                            let count = article_images_since_reload.entry(aid.clone()).or_insert(0);
                            *count += 1;
                            if finished_all || *count >= 4 {
                                *count = 0;
                                to_reload.push(aid);
                            }
                        }
                        if !to_reload.is_empty()
                            && let Ok(d) = db.lock()
                        {
                            for aid in to_reload {
                                if let Ok(Some((detail, _))) = d.load_article_detail(
                                    &aid,
                                    &images_dir_actor,
                                    &failed_image_hashes,
                                ) {
                                    emit(RssEvent::ArticleLoaded { detail });
                                }
                            }
                        }
                    }
                    RssCmd::MarkSeen {
                        effect_id,
                        article_ids,
                        seen,
                    } => {
                        let now_ms = Utc::now().timestamp_millis();
                        let res = db
                            .lock()
                            .map_err(|_| "DB lock poisoned".to_string())
                            .and_then(|d| {
                                d.mark_articles_seen(&article_ids, seen, now_ms)
                                    .map_err(|e| e.to_string())
                            });
                        match res {
                            Ok(updated) => {
                                if updated > 0 {
                                    notify_sync_dirty();
                                }
                                if let Some(eid) = effect_id {
                                    emit(RssEvent::EffectCompleted {
                                        effect_id: eid,
                                        detail: format!("Marked {updated} article(s)"),
                                    });
                                }
                                emit_hydration(&db, &active_filter, &open_filters);
                                reconcile_open_articles(
                                    &db,
                                    &open_articles,
                                    Some(&article_ids),
                                    &failed_image_hashes,
                                    &mut article_pending_images,
                                    &mut image_hash_waiters,
                                    &mut inflight_images,
                                );
                            }
                            Err(reason) => {
                                if let Some(eid) = effect_id {
                                    emit(RssEvent::EffectFailed {
                                        effect_id: eid,
                                        reason,
                                    });
                                }
                            }
                        }
                    }
                    RssCmd::Subscribe {
                        effect_id,
                        panel_id,
                        raw_url,
                    } => {
                        // Fast local precheck on actor, then perform ALL network + XML parsing OFF-actor
                        // so MarkSeen / QueryArticles / LoadArticle / Fence NEVER stall!
                        let precheck = normalize_user_input_url(&raw_url).and_then(|norm| {
                            let already = db
                                .lock()
                                .map_err(|_| "DB lock poisoned".to_string())?
                                .is_actively_subscribed(&norm)
                                .map_err(|e| e.to_string())?;
                            if already {
                                Err("Already subscribed to this feed".into())
                            } else {
                                Ok(norm)
                            }
                        });
                        match precheck {
                            Ok(normalized) => {
                                let tx_back = tx_worker.clone();
                                #[cfg(feature = "test-harness")]
                                let ov = overrides_actor.clone();
                                tokio::spawn(async move {
                                    let outcome = fetch_and_prepare_subscribe(
                                        normalized,
                                        #[cfg(feature = "test-harness")]
                                        ov,
                                    )
                                    .await;
                                    let _ = tx_back.send(RssCmd::CompleteSubscribe {
                                        effect_id,
                                        panel_id,
                                        outcome,
                                    });
                                });
                            }
                            Err(error) => {
                                if let Some(eid) = effect_id {
                                    emit(RssEvent::EffectFailed {
                                        effect_id: eid,
                                        reason: error.clone(),
                                    });
                                }
                                emit(RssEvent::SubscribeFailed { panel_id, error });
                            }
                        }
                    }
                    RssCmd::CompleteSubscribe {
                        effect_id,
                        panel_id,
                        outcome,
                    } => {
                        let committed = outcome.and_then(|prep| commit_prepared_subscribe(&db, prep));
                        match committed {
                            Ok(SubscribeResult::Subscribed {
                                feed_id,
                                title,
                                url,
                                article_count,
                            }) => {
                                notify_sync_dirty();
                                kick_actor.notify_one();
                                if let Some(eid) = effect_id {
                                    emit(RssEvent::EffectCompleted {
                                        effect_id: eid,
                                        detail: format!("Subscribed to {title}"),
                                    });
                                }
                                emit_hydration(&db, &active_filter, &open_filters);
                                emit(RssEvent::Subscribed {
                                    panel_id,
                                    feed_id,
                                    title,
                                    url,
                                    article_count,
                                });
                            }
                            Ok(SubscribeResult::Choices {
                                input_url,
                                candidates,
                            }) => {
                                if let Some(eid) = effect_id {
                                    emit(RssEvent::EffectCompleted {
                                        effect_id: eid,
                                        detail: format!("Discovered {} feeds", candidates.len()),
                                    });
                                }
                                emit(RssEvent::DiscoveryChoices {
                                    panel_id,
                                    input_url,
                                    candidates,
                                });
                            }
                            Err(error) => {
                                if let Some(eid) = effect_id {
                                    emit(RssEvent::EffectFailed {
                                        effect_id: eid,
                                        reason: error.clone(),
                                    });
                                }
                                emit(RssEvent::SubscribeFailed { panel_id, error });
                            }
                        }
                    }
                    RssCmd::SetFeedsSubscribed {
                        effect_id,
                        feed_ids,
                        subscribed,
                    } => {
                        let now_ms = Utc::now().timestamp_millis();
                        let res = db
                            .lock()
                            .map_err(|_| "DB lock poisoned".to_string())
                            .and_then(|d| {
                                d.set_feeds_subscribed(&feed_ids, subscribed, now_ms)
                                    .map_err(|e| e.to_string())
                            });
                        match res {
                            Ok(changed) => {
                                if !changed.is_empty() {
                                    notify_sync_dirty();
                                    if subscribed {
                                        kick_actor.notify_one();
                                    }
                                }
                                if let Some(eid) = effect_id {
                                    let verb = if subscribed { "Restored" } else { "Unsubscribed" };
                                    emit(RssEvent::EffectCompleted {
                                        effect_id: eid,
                                        detail: format!("{verb} {} feed(s)", changed.len()),
                                    });
                                }
                                emit_hydration(&db, &active_filter, &open_filters);
                                reconcile_open_articles(
                                    &db,
                                    &open_articles,
                                    None,
                                    &failed_image_hashes,
                                    &mut article_pending_images,
                                    &mut image_hash_waiters,
                                    &mut inflight_images,
                                );
                            }
                            Err(reason) => {
                                if let Some(eid) = effect_id {
                                    emit(RssEvent::EffectFailed {
                                        effect_id: eid,
                                        reason,
                                    });
                                }
                            }
                        }
                    }
                    RssCmd::ImportOpml {
                        effect_id,
                        panel_id,
                        input,
                    } => {
                        let tx_back = tx_worker.clone();
                        tokio::spawn(async move {
                            let parsed =
                                tokio::task::spawn_blocking(move || load_opml_input(&input))
                                    .await
                                    .map_err(|e| e.to_string())
                                    .and_then(|r| r);
                            let _ = tx_back.send(RssCmd::CompleteImportOpml {
                                effect_id,
                                panel_id,
                                parsed,
                            });
                        });
                    }
                    RssCmd::CompleteImportOpml {
                        effect_id,
                        panel_id,
                        parsed,
                    } => {
                        match parsed {
                            Ok(doc) => {
                                let now_ms = Utc::now().timestamp_millis();
                                let res = db
                                    .lock()
                                    .map_err(|_| "DB lock poisoned".to_string())
                                    .and_then(|d| {
                                        d.import_opml_subscriptions(&doc.feeds, doc.skipped, now_ms)
                                            .map_err(|e| e.to_string())
                                    });
                                match res {
                                    Ok(result) => {
                                        if result.added > 0 {
                                            notify_sync_dirty();
                                            kick_actor.notify_one();
                                        }
                                        if let Some(eid) = effect_id {
                                            emit(RssEvent::EffectCompleted {
                                                effect_id: eid,
                                                detail: result.summary(),
                                            });
                                        }
                                        emit_hydration(&db, &active_filter, &open_filters);
                                        emit(RssEvent::OpmlImported { panel_id, result });
                                    }
                                    Err(error) => {
                                        if let Some(eid) = effect_id {
                                            emit(RssEvent::EffectFailed {
                                                effect_id: eid,
                                                reason: error.clone(),
                                            });
                                        }
                                        emit(RssEvent::OpmlImportFailed { panel_id, error });
                                    }
                                }
                            }
                            Err(error) => {
                                if let Some(eid) = effect_id {
                                    emit(RssEvent::EffectFailed {
                                        effect_id: eid,
                                        reason: error.clone(),
                                    });
                                }
                                emit(RssEvent::OpmlImportFailed { panel_id, error });
                            }
                        }
                    }
                    RssCmd::Refresh {
                        effect_id,
                        feed_ids,
                    } => {
                        let res = db
                            .lock()
                            .map_err(|_| "DB lock poisoned".to_string())
                            .and_then(|d| {
                                d.request_refresh(feed_ids.as_deref())
                                    .map_err(|e| e.to_string())
                            });
                        match res {
                            Ok(queued) => {
                                kick_actor.notify_one();
                                if let Some(eid) = effect_id {
                                    emit(RssEvent::EffectCompleted {
                                        effect_id: eid,
                                        detail: format!("Queued {queued} feed(s) for refresh"),
                                    });
                                }
                                emit_hydration(&db, &active_filter, &open_filters);
                            }
                            Err(reason) => {
                                if let Some(eid) = effect_id {
                                    emit(RssEvent::EffectFailed {
                                        effect_id: eid,
                                        reason,
                                    });
                                }
                            }
                        }
                    }
                    RssCmd::RemoteSyncApplied => {
                        kick_actor.notify_one();
                        emit_hydration(&db, &active_filter, &open_filters);
                        reconcile_open_articles(
                            &db,
                            &open_articles,
                            None,
                            &failed_image_hashes,
                            &mut article_pending_images,
                            &mut image_hash_waiters,
                            &mut inflight_images,
                        );
                    }
                    RssCmd::EmitHydration { reconcile_articles } => {
                        emit_hydration(&db, &active_filter, &open_filters);
                        if reconcile_articles {
                            reconcile_open_articles(
                                &db,
                                &open_articles,
                                None,
                                &failed_image_hashes,
                                &mut article_pending_images,
                                &mut image_hash_waiters,
                                &mut inflight_images,
                            );
                        }
                    }
                    RssCmd::Fence(reply) => {
                        let _ = reply.send(());
                    }
                    RssCmd::AgentAction { name, args, reply } => {
                        if name == "rss.subscribe" {
                            let url_res = args
                                .get("url")
                                .and_then(Value::as_str)
                                .ok_or_else(|| "missing required 'url' string".to_string())
                                .and_then(normalize_user_input_url)
                                .and_then(|norm| {
                                    let already = db
                                        .lock()
                                        .map_err(|_| "DB lock poisoned".to_string())?
                                        .is_actively_subscribed(&norm)
                                        .map_err(|e| e.to_string())?;
                                    if already {
                                        Err("Already subscribed to this feed".into())
                                    } else {
                                        Ok(norm)
                                    }
                                });
                            match url_res {
                                Ok(normalized) => {
                                    let tx_back = tx_worker.clone();
                                    #[cfg(feature = "test-harness")]
                                    let ov = overrides_actor.clone();
                                    tokio::spawn(async move {
                                        let outcome = fetch_and_prepare_subscribe(
                                            normalized,
                                            #[cfg(feature = "test-harness")]
                                            ov,
                                        )
                                        .await;
                                        let _ = tx_back.send(RssCmd::CompleteAgentSubscribe {
                                            outcome,
                                            reply,
                                        });
                                    });
                                }
                                Err(err) => {
                                    let _ = reply.send(Err(err));
                                }
                            }
                        } else {
                            let dirty_cb = sync_dirty_agent_slot
                                .lock()
                                .ok()
                                .and_then(|g| g.clone());
                            let mutates_articles =
                                matches!(name.as_str(), "rss.unsubscribe" | "rss.mark_seen");
                            let res = execute_local_agent_action(
                                &db,
                                &name,
                                &args,
                                &kick_actor,
                                dirty_cb.as_ref(),
                            )
                            .await;
                            if res.is_ok() {
                                emit_hydration(&db, &active_filter, &open_filters);
                                if mutates_articles {
                                    reconcile_open_articles(
                                        &db,
                                        &open_articles,
                                        None,
                                        &failed_image_hashes,
                                        &mut article_pending_images,
                                        &mut image_hash_waiters,
                                        &mut inflight_images,
                                    );
                                }
                            }
                            let _ = reply.send(res);
                        }
                    }
                    RssCmd::CompleteAgentSubscribe { outcome, reply } => {
                        let dirty_cb = sync_dirty_agent_slot
                            .lock()
                            .ok()
                            .and_then(|g| g.clone());
                        let res = outcome
                            .and_then(|prep| commit_prepared_subscribe(&db, prep))
                            .map(|sub| format_agent_subscribe_result(sub, &kick_actor, dirty_cb.as_ref()));
                        if res.is_ok() {
                            emit_hydration(&db, &active_filter, &open_filters);
                        }
                        let _ = reply.send(res);
                    }
                    RssCmd::Shutdown => break,
                }
            }
        });

        // Spawn STRICTLY ONE sequential RefreshWorker for all subscriptions (zero FD exhaustion).
        // All SQLite reads/writes + HTML rendering run inside `spawn_blocking` so Tokio async
        // worker threads are NEVER blocked!
        if config.enable_background_refresh {
            let db_path_ref = db_path.clone();
            let kick_ref = refresh_kick.clone();
            let shutdown_ref = shutdown.clone();
            let active_ref = active_refresh_feed.clone();
            let tx_ref = tx.clone();
            #[cfg(feature = "test-harness")]
            let overrides_ref = config.media_host_overrides.clone();

            rt.spawn(async move {
                let db = match tokio::task::spawn_blocking(move || RssDb::open(&db_path_ref)).await {
                    Ok(Ok(d)) => Arc::new(Mutex::new(d)),
                    _ => return,
                };
                while !shutdown_ref.load(Ordering::Relaxed) {
                    let db_c = Arc::clone(&db);
                    let due_res = tokio::task::spawn_blocking(move || {
                        db_c.lock()
                            .map_err(|_| "DB lock poisoned".to_string())?
                            .next_due_feed()
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));

                    let due = match due_res {
                        Ok(Some(row)) => row,
                        Ok(None) => {
                            if let Ok(mut g) = active_ref.lock() {
                                *g = None;
                            }
                            kick_ref.notified().await;
                            continue;
                        }
                        Err(_) => {
                            if let Ok(mut g) = active_ref.lock() {
                                *g = None;
                            }
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_secs(STORE_RETRY_SECS)) => {}
                                _ = kick_ref.notified() => {}
                            }
                            continue;
                        }
                    };

                    let now_ms = Utc::now().timestamp_millis();
                    if due.requested_seq == due.completed_seq
                        && let Some(checked) = due.checked_ms
                    {
                        let elapsed = now_ms.saturating_sub(checked);
                        if elapsed < REFRESH_INTERVAL_MS {
                            if let Ok(mut g) = active_ref.lock() {
                                *g = None;
                            }
                            let wait_ms =
                                (REFRESH_INTERVAL_MS - elapsed).clamp(100, REFRESH_INTERVAL_MS) as u64;
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                                _ = kick_ref.notified() => {}
                            }
                            continue;
                        }
                    }

                    if let Ok(mut g) = active_ref.lock() {
                        *g = Some(due.feed_id.clone());
                    }
                    let _ = tx_ref.send(RssCmd::EmitHydration {
                        reconcile_articles: false,
                    });

                    let fetch_res = fetch_url_ssrf_safe(
                        &due.url,
                        Some(&due.etag),
                        Some(&due.last_modified),
                        #[cfg(feature = "test-harness")]
                        overrides_ref.as_ref(),
                    )
                    .await;

                    if shutdown_ref.load(Ordering::Relaxed) {
                        break;
                    }

                    let done_ms = Utc::now().timestamp_millis();
                    let db_c = Arc::clone(&db);
                    let feed_id = due.feed_id.clone();
                    let feed_url = due.url.clone();
                    let req_seq = due.requested_seq;
                    let (write_ok, ingested_any) = tokio::task::spawn_blocking(move || {
                        let Ok(guard) = db_c.lock() else {
                            return (false, false);
                        };
                        match fetch_res {
                            Ok(FetchResponse::NotModified) => (
                                guard
                                    .record_refresh_outcome(&feed_id, done_ms, req_seq, "")
                                    .is_ok(),
                                false,
                            ),
                            Ok(FetchResponse::Body {
                                final_url,
                                bytes,
                                etag,
                                last_modified,
                                charset,
                            }) => match parse_feed(&bytes, &final_url, charset.as_deref()) {
                                Ok(parsed) => match guard.ingest_fetched_feed(
                                    &feed_id,
                                    &feed_url,
                                    &parsed,
                                    &etag,
                                    &last_modified,
                                    done_ms,
                                    Some(req_seq),
                                ) {
                                    Ok(n) => (true, n > 0),
                                    Err(err) => {
                                        let _ = guard.record_refresh_outcome(
                                            &feed_id,
                                            done_ms,
                                            req_seq,
                                            &err.to_string(),
                                        );
                                        (false, false)
                                    }
                                },
                                Err(err) => (
                                    guard
                                        .record_refresh_outcome(&feed_id, done_ms, req_seq, &err)
                                        .is_ok(),
                                    false,
                                ),
                            },
                            Err(err) => (
                                guard
                                    .record_refresh_outcome(&feed_id, done_ms, req_seq, &err)
                                    .is_ok(),
                                false,
                            ),
                        }
                    })
                    .await
                    .unwrap_or((false, false));

                    if let Ok(mut g) = active_ref.lock() {
                        *g = None;
                    }
                    let _ = tx_ref.send(RssCmd::EmitHydration {
                        reconcile_articles: ingested_any,
                    });

                    if !write_ok {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(STORE_RETRY_SECS)) => {}
                            _ = kick_ref.notified() => {}
                        }
                    } else {
                        // Yield politely between sequential feeds.
                        tokio::task::yield_now().await;
                    }
                }
            });
        }

        Ok(Self {
            tx,
            events,
            refresh_kick,
            shutdown,
            on_sync_dirty: on_sync_dirty_slot,
            db_path,
            _rt: rt,
        })
    }

    /// Registers a callback fired after every synced RSS write (e.g. `SyncEngine::kick`).
    pub fn set_on_sync_dirty(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.on_sync_dirty.lock() {
            *guard = Some(cb);
        }
    }

    pub fn db_path(&self) -> &PathBuf {
        &self.db_path
    }

    pub fn drain_events(&self) -> Vec<RssEvent> {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }

    pub fn dispatch_effect(&self, effect_id: Option<u64>, effect: Effect) {
        match effect {
            Effect::RssQueryArticles {
                filter,
                persist_filter,
            } => {
                let _ = self.tx.send(RssCmd::QueryArticles {
                    filter,
                    persist_filter,
                });
            }
            Effect::RssLoadArticle { article_id } => {
                let _ = self.tx.send(RssCmd::LoadArticle { article_id });
            }
            Effect::RssMarkSeen { article_ids, seen } => {
                let _ = self.tx.send(RssCmd::MarkSeen {
                    effect_id,
                    article_ids,
                    seen,
                });
            }
            Effect::RssSubscribe { panel_id, raw_url } => {
                let _ = self.tx.send(RssCmd::Subscribe {
                    effect_id,
                    panel_id,
                    raw_url,
                });
            }
            Effect::RssSetFeedsSubscribed {
                feed_ids,
                subscribed,
            } => {
                let _ = self.tx.send(RssCmd::SetFeedsSubscribed {
                    effect_id,
                    feed_ids,
                    subscribed,
                });
            }
            Effect::RssImportOpml { panel_id, input } => {
                let _ = self.tx.send(RssCmd::ImportOpml {
                    effect_id,
                    panel_id,
                    input,
                });
            }
            Effect::RssRefresh { feed_ids } => {
                let _ = self.tx.send(RssCmd::Refresh {
                    effect_id,
                    feed_ids,
                });
            }
            _ => {}
        }
    }

    /// Called by Desktop / Android host whenever the set of open `rss.articles` panel filters or
    /// open `rss.article` panels changes, ensuring every panel gets its own isolated filter slice
    /// and every open article is reconciled on remote sync / unsubscribe / seen mutations.
    pub fn sync_open_state(&self, open_filters: Vec<String>, open_articles: Vec<String>) {
        let _ = self.tx.send(RssCmd::SyncOpenState {
            open_filters,
            open_articles,
        });
    }

    /// Called by Desktop / Android host when `SyncEvent::RemoteApplied` touches `rss_feeds` or `rss_seen`.
    pub fn notify_remote_sync(&self) {
        let _ = self.tx.send(RssCmd::RemoteSyncApplied);
    }

    /// Wakes the single sequential `RefreshWorker` immediately.
    pub fn kick_refresh(&self) {
        self.refresh_kick.notify_one();
    }

    /// FIFO write fence: blocks until every previously dispatched local write has committed to SQLite.
    pub fn after_local_writes_blocking(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(RssCmd::Fence(tx)).is_ok() {
            let _ = rx.blocking_recv();
        }
    }

    /// Async FIFO write fence for Tokio callers (AgentEngine / CustomPanelRuntime).
    pub async fn after_local_writes(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(RssCmd::Fence(tx)).is_ok() {
            let _ = rx.await;
        }
    }

    /// Non-blocking callback FIFO write fence matching `MailEngine::after_local_writes`.
    pub fn after_local_writes_cb(&self, on_done: impl FnOnce() + Send + 'static) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(RssCmd::Fence(tx)).is_ok() {
            self._rt.spawn(async move {
                let _ = rx.await;
                on_done();
            });
        } else {
            on_done();
        }
    }

    /// Executes a declarative `rss.*` agent action on the serialized RSS actor (blocking).
    pub fn execute_agent_action_blocking(
        &self,
        name: &str,
        args: Value,
    ) -> Result<Value, String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(RssCmd::AgentAction {
                name: name.to_string(),
                args,
                reply: tx,
            })
            .map_err(|_| "RSS engine is stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "RSS engine dropped agent action reply".to_string())?
    }

    /// Executes a declarative `rss.*` agent action asynchronously.
    pub async fn execute_agent_action(&self, name: &str, args: Value) -> Result<Value, String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(RssCmd::AgentAction {
                name: name.to_string(),
                args,
                reply: tx,
            })
            .map_err(|_| "RSS engine is stopped".to_string())?;
        rx.await
            .map_err(|_| "RSS engine dropped agent action reply".to_string())?
    }
}

impl Drop for RssEngine {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.refresh_kick.notify_waiters();
        let _ = self.tx.send(RssCmd::Shutdown);
    }
}

enum SubscribeResult {
    Subscribed {
        feed_id: String,
        title: String,
        url: String,
        article_count: usize,
    },
    Choices {
        input_url: String,
        candidates: Vec<RssDiscoveredFeed>,
    },
}

async fn fetch_and_prepare_subscribe(
    normalized: String,
    #[cfg(feature = "test-harness")] overrides: Option<MediaHostOverrides>,
) -> Result<PreparedSubscribe, String> {
    let response = fetch_url_ssrf_safe(
        &normalized,
        None,
        None,
        #[cfg(feature = "test-harness")]
        overrides.as_ref(),
    )
    .await?;

    let FetchResponse::Body {
        final_url,
        bytes,
        etag,
        last_modified,
        charset,
    } = response
    else {
        return Err("Unexpected 304 Not Modified response".into());
    };

    let canon_final = canonical_feed_url(&final_url).unwrap_or_else(|_| normalized.clone());
    let parse_url = canon_final.clone();
    let parse_bytes = bytes.clone();
    let parse_cs = charset.clone();
    let parsed_direct = tokio::task::spawn_blocking(move || {
        parse_feed(&parse_bytes, &parse_url, parse_cs.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Ok(parsed) = parsed_direct {
        return Ok(PreparedSubscribe::Parsed {
            title_hint: initial_title(&canon_final),
            canon_url: canon_final,
            parsed,
            etag,
            last_modified,
        });
    }

    // Not a direct feed: scan HTML for `<link rel="alternate">` feeds off-thread.
    let final_url_c = final_url.clone();
    let discovered = tokio::task::spawn_blocking(move || {
        let html_str = String::from_utf8_lossy(&bytes);
        discover_feeds_from_html(&html_str, &final_url_c)
    })
    .await
    .map_err(|e| e.to_string())?;

    if discovered.is_empty() {
        return Err("No RSS, Atom, or JSON feed found at this address".into());
    }
    if discovered.len() > 1 {
        let candidates = discovered
            .into_iter()
            .map(|d| RssDiscoveredFeed {
                title: d.title,
                url: d.url,
                format: d.format,
            })
            .collect();
        return Ok(PreparedSubscribe::Choices {
            input_url: normalized,
            candidates,
        });
    }

    // Exactly 1 alternate feed discovered: fetch AND parse it; fail cleanly if it cannot be fetched/parsed!
    let single = &discovered[0];
    let second = fetch_url_ssrf_safe(
        &single.url,
        None,
        None,
        #[cfg(feature = "test-harness")]
        overrides.as_ref(),
    )
    .await
    .map_err(|e| format!("Discovered feed '{}' failed to fetch: {e}", single.url))?;

    let FetchResponse::Body {
        final_url: feed_final,
        bytes: feed_bytes,
        etag: f_etag,
        last_modified: f_mod,
        charset: f_cs,
    } = second
    else {
        return Err(format!(
            "Discovered feed '{}' returned unexpected 304 Not Modified",
            single.url
        ));
    };

    let feed_canon = canonical_feed_url(&feed_final).unwrap_or_else(|_| single.url.clone());
    let parse_url2 = feed_canon.clone();
    let parsed = tokio::task::spawn_blocking(move || {
        parse_feed(&feed_bytes, &parse_url2, f_cs.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("Discovered feed '{}' failed to parse: {e}", single.url))?;

    Ok(PreparedSubscribe::Parsed {
        canon_url: feed_canon,
        title_hint: single.title.clone(),
        parsed,
        etag: f_etag,
        last_modified: f_mod,
    })
}

fn commit_prepared_subscribe(
    db: &Arc<Mutex<RssDb>>,
    prepared: PreparedSubscribe,
) -> Result<SubscribeResult, String> {
    match prepared {
        PreparedSubscribe::Choices {
            input_url,
            candidates,
        } => Ok(SubscribeResult::Choices {
            input_url,
            candidates,
        }),
        PreparedSubscribe::Parsed {
            canon_url,
            title_hint,
            parsed,
            etag,
            last_modified,
        } => {
            let now_ms = Utc::now().timestamp_millis();
            let guard = db.lock().map_err(|_| "DB lock poisoned".to_string())?;
            if guard
                .is_actively_subscribed(&canon_url)
                .map_err(|e| e.to_string())?
            {
                return Err("Already subscribed to this feed".into());
            }
            let (feed_id, _, article_count) = guard
                .subscribe_feed(
                    &canon_url,
                    &title_hint,
                    Some((&parsed, &etag, &last_modified)),
                    now_ms,
                )
                .map_err(|e| e.to_string())?;
            Ok(SubscribeResult::Subscribed {
                feed_id,
                title: parsed.title,
                url: canon_url,
                article_count,
            })
        }
    }
}

fn format_agent_subscribe_result(
    sub: SubscribeResult,
    refresh_kick: &Arc<Notify>,
    on_sync_dirty: Option<&Arc<dyn Fn() + Send + Sync>>,
) -> Value {
    match sub {
        SubscribeResult::Subscribed {
            feed_id,
            title,
            url,
            article_count,
        } => {
            if let Some(dirty) = on_sync_dirty {
                dirty();
            }
            refresh_kick.notify_one();
            json!({
                "status": "subscribed",
                "feed_id": feed_id,
                "title": title,
                "url": url,
                "article_count": article_count,
                "panel_link": format!("superapp://panel/rss.articles/@unseen%20@feed_id:{feed_id}"),
            })
        }
        SubscribeResult::Choices { candidates, .. } => {
            let list: Vec<Value> = candidates
                .into_iter()
                .map(|c| json!({ "title": c.title, "url": c.url, "format": c.format }))
                .collect();
            json!({
                "status": "choices",
                "candidates": list,
            })
        }
    }
}

async fn execute_local_agent_action(
    db: &Arc<Mutex<RssDb>>,
    name: &str,
    args: &Value,
    refresh_kick: &Arc<Notify>,
    on_sync_dirty: Option<&Arc<dyn Fn() + Send + Sync>>,
) -> Result<Value, String> {
    match name {
        "rss.unsubscribe" => {
            let feed_id = args
                .get("feed_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing required 'feed_id' string".to_string())?;
            let now_ms = Utc::now().timestamp_millis();
            let changed = db
                .lock()
                .map_err(|_| "DB lock poisoned".to_string())?
                .set_feeds_subscribed(&[feed_id.to_string()], false, now_ms)
                .map_err(|e| e.to_string())?;
            if !changed.is_empty()
                && let Some(dirty) = on_sync_dirty
            {
                dirty();
            }
            Ok(json!({
                "feed_id": feed_id,
                "subscribed": false,
                "changed": !changed.is_empty(),
            }))
        }
        "rss.mark_seen" => {
            let seen = args
                .get("seen")
                .and_then(Value::as_bool)
                .ok_or_else(|| "missing required 'seen' boolean".to_string())?;
            let now_ms = Utc::now().timestamp_millis();
            let mut updated = 0usize;
            let guard = db.lock().map_err(|_| "DB lock poisoned".to_string())?;
            if let Some(arr) = args.get("article_ids").and_then(Value::as_array) {
                let ids: Vec<String> = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                updated += guard
                    .mark_articles_seen(&ids, seen, now_ms)
                    .map_err(|e| e.to_string())?;
            }
            if let Some(fid) = args.get("feed_id").and_then(Value::as_str)
                && !fid.trim().is_empty()
            {
                updated += guard
                    .mark_feed_seen(fid, seen, now_ms)
                    .map_err(|e| e.to_string())?;
            }
            drop(guard);
            if updated > 0
                && let Some(dirty) = on_sync_dirty
            {
                dirty();
            }
            Ok(json!({
                "updated_count": updated,
                "seen": seen,
            }))
        }
        "rss.refresh" => {
            let ids = args
                .get("feed_id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| vec![s.to_string()]);
            let queued = db
                .lock()
                .map_err(|_| "DB lock poisoned".to_string())?
                .request_refresh(ids.as_deref())
                .map_err(|e| e.to_string())?;
            refresh_kick.notify_one();
            Ok(json!({ "queued_feeds": queued }))
        }
        "rss.read_article" => {
            let article_id = args
                .get("article_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing required 'article_id' string".to_string())?;
            let offset = args
                .get("offset")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let page = db
                .lock()
                .map_err(|_| "DB lock poisoned".to_string())?
                .read_article_paginated(article_id, offset)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("RSS article '{article_id}' not found"))?;
            Ok(json!({
                "article_id": page.article_id,
                "feed_id": page.feed_id,
                "feed_title": page.feed_title,
                "title": page.title,
                "author": page.author,
                "url": page.url,
                "published_ms": page.published_ms,
                "seen": page.seen,
                "body_text": page.body_text,
                "offset": page.offset,
                "total_bytes": page.total_bytes,
                "next_offset": page.next_offset,
                "panel_link": format!("superapp://panel/rss.article/{}", page.article_id),
            }))
        }
        "rss.import_opml" => {
            let opml_xml = args
                .get("opml_xml")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing required 'opml_xml' string".to_string())?
                .to_string();
            let doc = tokio::task::spawn_blocking(move || parse_opml(opml_xml.as_bytes()))
                .await
                .map_err(|e| e.to_string())??;
            let now_ms = Utc::now().timestamp_millis();
            let result = db
                .lock()
                .map_err(|_| "DB lock poisoned".to_string())?
                .import_opml_subscriptions(&doc.feeds, doc.skipped, now_ms)
                .map_err(|e| e.to_string())?;
            if result.added > 0 {
                if let Some(dirty) = on_sync_dirty {
                    dirty();
                }
                refresh_kick.notify_one();
            }
            Ok(json!({
                "added": result.added,
                "existing": result.existing,
                "skipped": result.skipped,
                "summary": result.summary(),
            }))
        }
        other => Err(format!("unknown RSS action '{other}'")),
    }
}

/// Executes a declarative `rss.*` agent action directly against `db_path` when no live
/// `RssEngine` actor is attached (e.g. standalone `AgentEngine` tests).
pub async fn execute_agent_action_standalone(
    db_path: &Path,
    name: &str,
    args: &Value,
    on_sync_dirty: Option<&Arc<dyn Fn() + Send + Sync>>,
) -> Result<Value, String> {
    let db = RssDb::open(db_path).map_err(|e| format!("failed to open RSS db: {e}"))?;
    let db_arc = Arc::new(Mutex::new(db));
    let dummy_kick = Arc::new(Notify::new());
    if name == "rss.subscribe" {
        let url = args
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required 'url' string".to_string())?;
        let norm = normalize_user_input_url(url)?;
        let already = db_arc
            .lock()
            .map_err(|_| "DB lock poisoned".to_string())?
            .is_actively_subscribed(&norm)
            .map_err(|e| e.to_string())?;
        if already {
            return Err("Already subscribed to this feed".into());
        }
        let prep = fetch_and_prepare_subscribe(
            norm,
            #[cfg(feature = "test-harness")]
            None,
        )
        .await?;
        let sub = commit_prepared_subscribe(&db_arc, prep)?;
        return Ok(format_agent_subscribe_result(sub, &dummy_kick, on_sync_dirty));
    }
    execute_local_agent_action(&db_arc, name, args, &dummy_kick, on_sync_dirty).await
}

/// Fetches a public HTTP(S) URL with SSRF DNS pinning on EVERY redirect hop (up to 5 hops),
/// ONE single enclosing 30s deadline across DNS + all redirects + body streaming,
/// `.no_proxy()` unconditionally (so `HTTP_PROXY` cannot bypass the DNS pin),
/// conditional request headers, and a strict 8 MiB streaming byte cap.
async fn fetch_url_ssrf_safe(
    raw_url: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
    #[cfg(feature = "test-harness")] overrides: Option<&MediaHostOverrides>,
) -> Result<FetchResponse, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(HTTP_TIMEOUT_SECS);
    tokio::time::timeout_at(
        deadline,
        fetch_url_ssrf_safe_inner(
            raw_url,
            etag,
            last_modified,
            deadline,
            #[cfg(feature = "test-harness")]
            overrides,
        ),
    )
    .await
    .map_err(|_| format!("feed request timed out after {HTTP_TIMEOUT_SECS}s"))?
}

async fn fetch_url_ssrf_safe_inner(
    raw_url: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
    deadline: tokio::time::Instant,
    #[cfg(feature = "test-harness")] overrides: Option<&MediaHostOverrides>,
) -> Result<FetchResponse, String> {
    let mut current_url = raw_url.to_string();
    for hop in 0..=MAX_REDIRECTS {
        #[cfg(feature = "test-harness")]
        let (parsed, host, addrs) =
            superapp_rich_html::images::resolve_public_target_with_overrides(
                &current_url,
                overrides,
            )
            .await?;
        #[cfg(not(feature = "test-harness"))]
        let (parsed, host, addrs) =
            superapp_rich_html::images::resolve_public_target(&current_url).await?;

        let remaining = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .max(Duration::from_millis(1));

        let client = Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(remaining)
            .connect_timeout(remaining.min(Duration::from_secs(10)))
            .user_agent("SuperappRSS/2.0")
            .resolve_to_addrs(&host, &addrs)
            .build()
            .map_err(|e| format!("HTTP client error: {e}"))?;

        let mut req = client.get(parsed.clone()).header(
            "Accept",
            "application/atom+xml, application/rss+xml, application/feed+json, application/xml, text/xml;q=0.9, text/html;q=0.8, */*;q=0.5",
        );
        if hop == 0 {
            if let Some(et) = etag
                && !et.is_empty()
            {
                req = req.header("If-None-Match", et);
            }
            if let Some(lm) = last_modified
                && !lm.is_empty()
            {
                req = req.header("If-Modified-Since", lm);
            }
        }

        let mut resp = req.send().await.map_err(|e| format!("network error: {e}"))?;
        let status = resp.status();

        if status.as_u16() == 304 {
            return Ok(FetchResponse::NotModified);
        }

        if status.is_redirection() {
            if hop >= MAX_REDIRECTS {
                return Err("too many redirects (> 5)".into());
            }
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err(format!("redirect HTTP {} missing Location header", status));
            };
            let next = parsed
                .join(loc.trim())
                .map_err(|_| "invalid redirect Location URL".to_string())?;
            current_url = next.to_string();
            continue;
        }

        if !status.is_success() {
            return Err(format!("feed returned HTTP {status}"));
        }

        let resp_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let resp_modified = resp
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let charset = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(extract_charset);

        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("error reading feed body: {e}"))?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_FEED_BYTES {
                return Err("feed exceeds 8 MiB".into());
            }
            buf.extend_from_slice(&chunk);
        }

        return Ok(FetchResponse::Body {
            final_url: current_url,
            bytes: buf,
            etag: resp_etag,
            last_modified: resp_modified,
            charset,
        });
    }
    Err("too many redirects".into())
}

fn extract_charset(ct: &str) -> Option<String> {
    for part in ct.split(';').skip(1) {
        let p = part.trim();
        if let Some((k, v)) = p.split_once('=')
            && k.trim().eq_ignore_ascii_case("charset")
        {
            let clean = v.trim().trim_matches('"').trim_matches('\'');
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    type MockHttpRoute = (u16, String, Vec<(String, String)>, Vec<u8>);

    async fn spawn_mock_http_server(
        routes: HashMap<String, MockHttpRoute>,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = Arc::new(routes);
        let handle = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req_str = String::from_utf8_lossy(&buf[..n]);
                    let path = req_str
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    let if_none_match = req_str
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("if-none-match:"))
                        .and_then(|l| l.split_once(':'))
                        .map(|(_, v)| v.trim().to_string());

                    if let Some((status, ct, extra_headers, body)) = routes.get(&path) {
                        let etag = extra_headers
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
                            .map(|(_, v)| v.as_str());
                        if let (Some(inm), Some(et)) = (if_none_match.as_deref(), etag)
                            && inm == et
                        {
                            let _ = stream
                                .write_all(b"HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await;
                            return;
                        }
                        let mut head = format!(
                            "HTTP/1.1 {status} OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in extra_headers {
                            head.push_str(&format!("{k}: {v}\r\n"));
                        }
                        head.push_str("\r\n");
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(body).await;
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                });
            }
        });
        (addr, handle)
    }

    #[test]
    fn site_auto_discovery_conditional_304_and_ssrf_redirect_guard_work() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut routes = HashMap::new();
        routes.insert(
            "/".to_string(),
            (
                200,
                "text/html; charset=utf-8".to_string(),
                vec![],
                br#"<html><head><link rel="alternate" type="application/atom+xml" title="Grumpy" href="/feed.atom"></head><body>Hi</body></html>"#.to_vec(),
            ),
        );
        routes.insert(
            "/feed.atom".to_string(),
            (
                200,
                "application/atom+xml".to_string(),
                vec![("ETag".into(), "\"v1\"".into())],
                br#"<feed xmlns="http://www.w3.org/2005/Atom"><title>Grumpy</title>
                    <entry><id>e1</id><title>Clip Post</title><link href="http://blog.example.com/e1"/>
                    <published>2026-09-01T09:00:00Z</published>
                    <content type="html"><![CDATA[<p><video autoplay muted loop src="/clip.mp4"></video></p><p>Caption</p>]]></content>
                    </entry></feed>"#.to_vec(),
            ),
        );
        routes.insert(
            "/evil-redirect".to_string(),
            (
                302,
                "text/plain".to_string(),
                vec![("Location".into(), "http://127.0.0.1/secret".into())],
                vec![],
            ),
        );

        let (addr, _server) = rt.block_on(spawn_mock_http_server(routes));
        let mut overrides = MediaHostOverrides::default();
        overrides
            .map
            .insert(("http".into(), "blog.example.com".into(), 80), addr);

        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = RssEngineConfig::new(tmp.path().to_path_buf());
        cfg.media_host_overrides = Some(overrides.clone());
        cfg.enable_background_refresh = false;

        let engine = RssEngine::start(cfg, Arc::new(|| {}), None).unwrap();

        // 1. Site URL auto-discovers single Atom feed, subscribes & ingests immediately!
        let res = engine
            .execute_agent_action_blocking("rss.subscribe", json!({ "url": "http://blog.example.com/" }))
            .unwrap();
        assert_eq!(res["status"], "subscribed");
        assert_eq!(res["title"], "Grumpy");
        assert_eq!(res["article_count"], 1);

        // 2. Conditional 304 works on subsequent fetch.
        let r304 = rt
            .block_on(fetch_url_ssrf_safe(
                "http://blog.example.com/feed.atom",
                Some("\"v1\""),
                None,
                Some(&overrides),
            ))
            .unwrap();
        assert!(matches!(r304, FetchResponse::NotModified));

        // 3. SSRF redirect to 127.0.0.1 is blocked on hop 1!
        let evil = rt.block_on(fetch_url_ssrf_safe(
            "http://blog.example.com/evil-redirect",
            None,
            None,
            Some(&overrides),
        ));
        assert!(evil.is_err(), "redirect to 127.0.0.1 MUST be blocked");
    }

    #[test]
    fn enabled_refresh_worker_304_multihop_ssrf_nonblocking_actor_and_open_reconcile() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let hits = Arc::new(AtomicU64::new(0));
        let hits_srv = Arc::clone(&hits);

        let (addr, _server) = rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let hits_c = Arc::clone(&hits_srv);
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req_str = String::from_utf8_lossy(&buf[..n]);
                        let path = req_str
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/")
                            .to_string();
                        let inm = req_str
                            .lines()
                            .find(|l| l.to_ascii_lowercase().starts_with("if-none-match:"))
                            .and_then(|l| l.split_once(':'))
                            .map(|(_, v)| v.trim().to_string());

                        match path.as_str() {
                            "/hop1" => {
                                let _ = stream
                                    .write_all(b"HTTP/1.1 302 Found\r\nLocation: http://worker.example.com/hop2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                    .await;
                            }
                            "/hop2" => {
                                let _ = stream
                                    .write_all(b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                    .await;
                            }
                            "/slow-feed.xml" => {
                                tokio::time::sleep(Duration::from_millis(500)).await;
                                let body = br#"<rss version="2.0"><channel><title>Slow</title></channel></rss>"#;
                                let head = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = stream.write_all(head.as_bytes()).await;
                                let _ = stream.write_all(body).await;
                            }
                            "/feed.xml" => {
                                hits_c.fetch_add(1, Ordering::SeqCst);
                                if inm.as_deref() == Some("\"w-v1\"") {
                                    let _ = stream
                                        .write_all(b"HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                        .await;
                                } else {
                                    let body = br#"<rss version="2.0"><channel><title>Worker Feed</title>
                                        <item><guid>w1</guid><title>Worker Item</title><link>http://worker.example.com/w1</link>
                                        <description>Hello worker</description></item></channel></rss>"#;
                                    let head = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nETag: \"w-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        body.len()
                                    );
                                    let _ = stream.write_all(head.as_bytes()).await;
                                    let _ = stream.write_all(body).await;
                                }
                            }
                            _ => {
                                let _ = stream
                                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                    .await;
                            }
                        }
                    });
                }
            });
            (addr, handle)
        });

        let mut overrides = MediaHostOverrides::default();
        overrides
            .map
            .insert(("http".into(), "worker.example.com".into(), 80), addr);

        // 1. Multi-hop SSRF redirect (hop1 -> hop2 -> AWS metadata IP) MUST be blocked!
        let hop_res = rt.block_on(fetch_url_ssrf_safe(
            "http://worker.example.com/hop1",
            None,
            None,
            Some(&overrides),
        ));
        assert!(hop_res.is_err(), "multi-hop redirect to 169.254.169.254 must be blocked");

        // 2. Start RssEngine WITH RefreshWorker enabled!
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = RssEngineConfig::new(tmp.path().to_path_buf());
        cfg.media_host_overrides = Some(overrides);
        cfg.enable_background_refresh = true;
        let engine = RssEngine::start(cfg, Arc::new(|| {}), None).unwrap();

        // Subscribe to fast feed first -> 1 article ingested with ETag "w-v1".
        let sub = engine
            .execute_agent_action_blocking("rss.subscribe", json!({ "url": "http://worker.example.com/feed.xml" }))
            .unwrap();
        let feed_id = sub["feed_id"].as_str().unwrap().to_string();

        // Trigger explicit background refresh -> RefreshWorker MUST send conditional If-None-Match -> 304!
        let hits_before = hits.load(Ordering::SeqCst);
        engine.dispatch_effect(None, Effect::RssRefresh { feed_ids: Some(vec![feed_id.clone()]) });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while hits.load(Ordering::SeqCst) <= hits_before && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(hits.load(Ordering::SeqCst) > hits_before, "RefreshWorker must execute conditional refresh");

        // 3. Slow subscribe runs OFF-actor: FIFO fence & MarkSeen complete immediately (<150ms) while 500ms slow fetch is in flight!
        engine.dispatch_effect(
            None,
            Effect::RssSubscribe {
                panel_id: None,
                raw_url: "http://worker.example.com/slow-feed.xml".into(),
            },
        );
        let t0 = std::time::Instant::now();
        engine.after_local_writes_blocking();
        assert!(
            t0.elapsed() < Duration::from_millis(250),
            "RSS actor must NOT block on slow subscribe network I/O (elapsed {:?})",
            t0.elapsed()
        );

        // 4. Open article reconciliation emits ArticleMissing when its feed is unsubscribed!
        let art_id = crate::article_id_for("http://worker.example.com/feed.xml", "w1");
        engine.sync_open_state(
            vec!["@unseen".into(), format!("@unseen @feed_id:{feed_id}")],
            vec![art_id.clone()],
        );
        engine.after_local_writes_blocking();
        let _ = engine.drain_events();
        engine.dispatch_effect(
            None,
            Effect::RssSetFeedsSubscribed {
                feed_ids: vec![feed_id],
                subscribed: false,
            },
        );
        engine.after_local_writes_blocking();
        let events = engine.drain_events();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, RssEvent::ArticleMissing { article_id } if article_id == &art_id)),
            "unsubscribing a feed must emit ArticleMissing for all open articles of that feed"
        );
    }

    #[test]
    fn reconcile_open_articles_fetches_newly_introduced_image_on_refresh() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let serve_v2 = Arc::new(AtomicBool::new(false));
        let serve_v2_srv = Arc::clone(&serve_v2);
        // Valid minimal 4x4 PNG bytes (not a 1x1 tracking pixel, which `process_raster` blocks).
        let png_bytes: Vec<u8> = {
            // Uncompressed zlib 4x4 RGB PNG (filter byte 0 + 12 bytes per row * 4 = 52 bytes).
            fn crc32(data: &[u8]) -> u32 {
                let mut c = 0xffff_ffffu32;
                for &b in data {
                    c ^= b as u32;
                    for _ in 0..8 {
                        c = if c & 1 != 0 {
                            (c >> 1) ^ 0xedb8_8320
                        } else {
                            c >> 1
                        };
                    }
                }
                !c
            }
            fn chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
                let mut out = Vec::with_capacity(12 + data.len());
                out.extend_from_slice(&(data.len() as u32).to_be_bytes());
                out.extend_from_slice(tag);
                out.extend_from_slice(data);
                let crc = crc32(&out[4..]);
                out.extend_from_slice(&crc.to_be_bytes());
                out
            }
            let mut ihdr = Vec::new();
            ihdr.extend_from_slice(&4u32.to_be_bytes());
            ihdr.extend_from_slice(&4u32.to_be_bytes());
            ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
            let mut row = vec![0u8]; // filter: None
            for _ in 0..4 {
                row.extend_from_slice(&[0x40, 0x40, 0x40]);
            }
            let raw = row.repeat(4);
            // Stored zlib block (CMF=0x78, FLG=0x01, BFINAL=1 BTYPE=00, LEN, NLEN, data, adler32)
            let mut zlib = vec![0x78, 0x01, 0x01];
            let len = raw.len() as u16;
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(&raw);
            let mut s1: u32 = 1;
            let mut s2: u32 = 0;
            for &b in &raw {
                s1 = (s1 + b as u32) % 65521;
                s2 = (s2 + s1) % 65521;
            }
            zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

            let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
            out.extend_from_slice(&chunk(b"IHDR", &ihdr));
            out.extend_from_slice(&chunk(b"IDAT", &zlib));
            out.extend_from_slice(&chunk(b"IEND", &[]));
            out
        };
        let png_srv = png_bytes.clone();

        let (addr, _server) = rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let v2 = Arc::clone(&serve_v2_srv);
                    let png = png_srv.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        if path == "/hero.png" {
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                png.len()
                            );
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.write_all(&png).await;
                        } else {
                            let body: &[u8] = if v2.load(Ordering::SeqCst) {
                                br#"<rss version="2.0"><channel><title>ImgFeed</title>
                                    <item><guid>img1</guid><title>Post</title><link>http://img.example.com/1</link>
                                    <description><![CDATA[<p>Updated with image</p><p><img src="http://img.example.com/hero.png" alt="Hero"/></p>]]></description></item>
                                </channel></rss>"#
                            } else {
                                br#"<rss version="2.0"><channel><title>ImgFeed</title>
                                    <item><guid>img1</guid><title>Post</title><link>http://img.example.com/1</link>
                                    <description><![CDATA[<p>Initial text only</p>]]></description></item>
                                </channel></rss>"#
                            };
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.write_all(body).await;
                        }
                    });
                }
            });
            (addr, handle)
        });

        let mut overrides = MediaHostOverrides::default();
        overrides
            .map
            .insert(("http".into(), "img.example.com".into(), 80), addr);

        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = RssEngineConfig::new(tmp.path().to_path_buf());
        cfg.media_host_overrides = Some(overrides);
        cfg.enable_background_refresh = true;
        let engine = RssEngine::start(cfg, Arc::new(|| {}), None).unwrap();

        let sub = engine
            .execute_agent_action_blocking(
                "rss.subscribe",
                json!({ "url": "http://img.example.com/feed.xml" }),
            )
            .unwrap();
        let fid = sub["feed_id"].as_str().unwrap().to_string();
        let aid = crate::article_id_for("http://img.example.com/feed.xml", "img1");

        // Open article BEFORE refresh introduces the new image.
        engine.sync_open_state(vec!["@unseen".into()], vec![aid.clone()]);
        engine.dispatch_effect(
            None,
            Effect::RssLoadArticle {
                article_id: aid.clone(),
            },
        );
        engine.after_local_writes_blocking();
        let _ = engine.drain_events();

        // Switch server to v2 (introducing hero.png) and trigger background refresh!
        serve_v2.store(true, Ordering::SeqCst);
        engine.dispatch_effect(
            None,
            Effect::RssRefresh {
                feed_ids: Some(vec![fid]),
            },
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut found_cached_hero = false;
        while std::time::Instant::now() < deadline {
            for ev in engine.drain_events() {
                if let RssEvent::ArticleLoaded { detail, .. } = ev
                    && detail.id == aid
                    && detail.reader_doc.blocks.iter().any(|b| {
                        matches!(
                            b,
                            superapp_core::DocBlock::Image {
                                local_path: Some(lp),
                                ..
                            } if !lp.is_empty()
                        )
                    })
                {
                    found_cached_hero = true;
                    break;
                }
            }
            if found_cached_hero {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            found_cached_hero,
            "reconcile_open_articles must schedule and cache newly introduced images on refresh"
        );
    }
}
