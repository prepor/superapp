//! Live `superapp-rss` runtime host integration & inline media playback bridge for macOS GPUI:
//! - Async `smol::channel` `RssEngine` wakeup bridge (0% idle CPU, zero blocking `Condvar`).
//! - `RssEvent` -> `ShellState` hydration, article loading, site discovery, OPML import, and 10s Undo alerts.
//! - Sync & Agent wiring (`SyncEngine::kick`, `AgentEngine::set_rss_engine`, `SyncEvent::RemoteApplied`).
//! - Main-thread `MediaCoordinator` ticker (0% idle CPU when no clips active; ~30 FPS while playing;
//!   strict `cx.drop_image` VRAM cleanup; SSRF validation off UI thread before `AVPlayer` runs).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::Context;
use superapp_core::{DocBlock, PanelId, PanelState};
use superapp_rss::{RssEngine, RssEngineConfig, RssEvent};

use crate::media_player::{MediaKey, MediaSpec, prepare_guarded_media_url};

use super::SuperappShell;
use super::deps::RssRuntimeMode;

const MEDIA_TICK_INTERVAL: Duration = Duration::from_millis(33);

impl SuperappShell {
    pub(super) fn start_rss_runtime(&mut self, mode: RssRuntimeMode, cx: &mut Context<Self>) {
        let (engine, wake_rx) = match mode {
            RssRuntimeMode::Disabled => return,
            RssRuntimeMode::Injected { engine, wake_rx } => (engine, wake_rx),
            RssRuntimeMode::Production => {
                let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
                let config = RssEngineConfig::macos_default();
                let sync_dirty = self.sync_engine.clone().map(|sync| {
                    Arc::new(move || {
                        sync.kick();
                    }) as Arc<dyn Fn() + Send + Sync>
                });
                let engine = match RssEngine::start(
                    config,
                    Arc::new(move || {
                        let _ = wake_tx.try_send(());
                    }),
                    sync_dirty,
                ) {
                    Ok(e) => Arc::new(e),
                    Err(err) => {
                        self.state.apply_rss_effect_outcome(
                            None,
                            false,
                            format!("RSS engine failed to start: {err}"),
                        );
                        return;
                    }
                };
                (engine, Some(wake_rx))
            }
        };

        // Wire live sync kick, agent tool executor, and custom panel SQL read FIFO fence.
        if let Some(ref sync) = self.sync_engine {
            let sync_c = Arc::clone(sync);
            engine.set_on_sync_dirty(Arc::new(move || {
                sync_c.kick();
            }));
        }
        if let Some(ref agent) = self.agent_engine {
            agent.set_rss_engine(Arc::clone(&engine));
        }
        if let Some(ref cp) = self.custom_panel_engine {
            let rss_c = Arc::clone(&engine);
            cp.set_before_sql_read_fence(Arc::new(move || {
                rss_c.after_local_writes_blocking();
            }));
        }

        self.state.enable_live_rss();
        self.rss_engine = Some(engine);
        self.sync_open_rss_state();

        // Drain initial synchronous hydration immediately.
        self.poll_rss_runtime(cx);

        let Some(rx) = wake_rx else {
            return;
        };

        self._rss_host_task = Some(cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                let alive = this
                    .update(cx, |shell, cx| {
                        shell.poll_rss_runtime(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    pub(super) fn poll_rss_runtime(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        let mut needs_camera = false;
        let now_ms = self.now_ms(cx);

        if let Some(engine) = self.rss_engine.clone() {
            for ev in engine.drain_events() {
                match ev {
                    RssEvent::Hydrated(hydration) => {
                        self.state.apply_rss_hydration(hydration);
                        if let Some(ref cp) = self.custom_panel_engine {
                            cp.notify_table_slice_changed(superapp_core::RSS_REACTIVE_TABLES);
                        }
                        changed = true;
                    }
                    RssEvent::ArticleLoaded { detail } => {
                        self.state.apply_rss_article_loaded(detail);
                        changed = true;
                    }
                    RssEvent::ArticleMissing { article_id } => {
                        self.state.apply_rss_article_missing(article_id);
                        changed = true;
                    }
                    RssEvent::Subscribed {
                        panel_id,
                        feed_id,
                        title,
                        ..
                    } => {
                        self.state.apply_rss_subscribed(panel_id, feed_id, title);
                        needs_camera = true;
                        changed = true;
                    }
                    RssEvent::DiscoveryChoices {
                        panel_id,
                        candidates,
                        ..
                    } => {
                        self.state
                            .apply_rss_discovery_choices(panel_id, candidates);
                        changed = true;
                    }
                    RssEvent::SubscribeFailed { panel_id, error } => {
                        self.state.apply_rss_subscribe_failed(panel_id, error);
                        changed = true;
                    }
                    RssEvent::OpmlImported { panel_id, result } => {
                        self.state.apply_rss_opml_imported(panel_id, result, now_ms);
                        changed = true;
                    }
                    RssEvent::OpmlImportFailed { panel_id, error } => {
                        self.state.apply_rss_opml_failed(panel_id, error);
                        changed = true;
                    }
                    RssEvent::EffectCompleted { effect_id, detail } => {
                        self.state
                            .apply_rss_effect_outcome(Some(effect_id), true, detail);
                        changed = true;
                    }
                    RssEvent::EffectFailed { effect_id, reason } => {
                        self.state
                            .apply_rss_effect_outcome(Some(effect_id), false, reason);
                        changed = true;
                    }
                }
            }
        }

        if needs_camera {
            self.animate_camera_to_focus();
        }
        if changed {
            self.flush_effects(cx);
            self.notify_state_changed(cx);
        }
    }

    /// Synchronizes all open `rss.articles` filter queries and open `rss.article` IDs to `RssEngine`
    /// so every open panel keeps an isolated result slice and receives live sync/unsubscribe updates.
    pub(super) fn sync_open_rss_state(&mut self) {
        let Some(ref engine) = self.rss_engine else {
            return;
        };
        let filters = self.state.open_rss_filters();
        let articles = self.state.open_rss_articles();
        if filters != self.last_open_rss_filters || articles != self.last_open_rss_articles {
            self.last_open_rss_filters = filters.clone();
            self.last_open_rss_articles = articles.clone();
            engine.sync_open_state(filters, articles);
        }
    }

    pub(super) fn drop_media_images(
        &self,
        images: Vec<Arc<gpui::RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        if images.is_empty() {
            return;
        }
        // Defer disposal until the current window callback finishes so GPUI has restored the
        // window into `App.windows` before `cx.drop_image(img, None)` evicts the atlas texture!
        cx.defer(move |cx| {
            for img in images {
                cx.drop_image(img, None);
            }
        });
    }

    pub(super) fn toggle_media_playback(
        &mut self,
        spec: MediaSpec,
        interactive: bool,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let (pending_req, dropped) = self.media.request_toggle_play(spec, interactive, now);
        self.drop_media_images(dropped, cx);

        if let Some((req_gen, req)) = pending_req {
            let key = req.key.clone();
            let raw_url = req.src_url.clone();
            cx.spawn(async move |this, cx| {
                let guarded_url = cx
                    .background_executor()
                    .spawn(async move { prepare_guarded_media_url(&raw_url) })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    let dropped = shell.media.finish_validation_and_play(
                        &key,
                        req_gen,
                        guarded_url,
                        Instant::now(),
                    );
                    shell.drop_media_images(dropped, cx);
                    shell.ensure_media_tick_loop(cx);
                    shell.notify_ui_only_changed(cx);
                });
            })
            .detach();
        } else {
            self.ensure_media_tick_loop(cx);
        }
        self.notify_ui_only_changed(cx);
    }

    pub(super) fn seek_media_fraction(
        &mut self,
        panel_id: PanelId,
        media_id: String,
        fraction: f32,
        cx: &mut Context<Self>,
    ) {
        let key = MediaKey::new(panel_id, media_id);
        if self.media.seek_fraction(&key, fraction, Instant::now()) {
            self.notify_ui_only_changed(cx);
        }
    }

    pub(super) fn toggle_media_mute(
        &mut self,
        panel_id: PanelId,
        media_id: String,
        default_muted: bool,
        cx: &mut Context<Self>,
    ) {
        let key = MediaKey::new(panel_id, media_id);
        self.media.toggle_mute(&key, default_muted);
        self.notify_ui_only_changed(cx);
    }

    pub(super) fn drain_pending_media_toggle(&mut self, cx: &mut Context<Self>) {
        if let Some(pid) = self.state.take_pending_media_toggle() {
            self.toggle_article_media_for_panel(pid, cx);
        }
    }

    pub(super) fn toggle_article_media_for_panel(
        &mut self,
        panel_id: PanelId,
        cx: &mut Context<Self>,
    ) {
        let blocks = self.rss_article_blocks_for_panel(panel_id);
        let preferred_id = self.media.active_media_id_for_panel(panel_id);
        let mut first_media: Option<MediaSpec> = None;
        let mut matched_media: Option<MediaSpec> = None;
        collect_media_specs(panel_id, &blocks, &mut |spec| {
            if first_media.is_none() {
                first_media = Some(spec.clone());
            }
            if preferred_id.as_deref() == Some(spec.key.media_id.as_str()) {
                matched_media = Some(spec);
            }
        });
        if let Some(spec) = matched_media.or(first_media) {
            let interactive = !self.media.is_muted(&spec.key, spec.muted);
            self.toggle_media_playback(spec, interactive, cx);
        }
    }

    /// Reconciles active decoders and viewport-gated silent autoplay loops against the exact set
    /// of media clips intersecting the live GPUI scroll viewport by at least 50%.
    pub(super) fn reconcile_media_with_visible_clips(
        &mut self,
        visible_clips: &HashSet<MediaKey>,
        cx: &mut Context<Self>,
    ) {
        let overview_or_blurred = self.state.overview_open || !self.window_active;
        let open_panels: HashSet<PanelId> = self.state.panels.keys().copied().collect();
        let visible_panels = if overview_or_blurred {
            HashSet::new()
        } else {
            self.visible_panel_ids()
        };
        let dropped = self.media.reconcile_visibility(
            &open_panels,
            &visible_panels,
            Some(visible_clips),
            overview_or_blurred,
        );
        self.drop_media_images(dropped, cx);

        if overview_or_blurred {
            self.last_visible_media.borrow_mut().clear();
            if !self.media.needs_active_tick() {
                self._media_tick_task = None;
            }
            return;
        }

        let now = Instant::now();
        let mut to_start = Vec::new();
        for pid in &visible_panels {
            let blocks = self.rss_article_blocks_for_panel(*pid);
            if blocks.is_empty() {
                continue;
            }
            collect_media_specs(*pid, &blocks, &mut |spec| {
                if spec.autoplay
                    && self.media.is_muted(&spec.key, spec.muted)
                    && visible_clips.contains(&spec.key)
                {
                    to_start.push(spec);
                }
            });
        }

        let mut started_any = false;
        for spec in to_start {
            if let Some((req_gen, req)) = self.media.maybe_request_autoplay(spec, visible_clips, now) {
                started_any = true;
                let key = req.key.clone();
                let raw_url = req.src_url.clone();
                cx.spawn(async move |this, cx| {
                    let guarded_url = cx
                        .background_executor()
                        .spawn(async move { prepare_guarded_media_url(&raw_url) })
                        .await;
                    let _ = this.update(cx, |shell, cx| {
                        let dropped = shell.media.finish_validation_and_play(
                            &key,
                            req_gen,
                            guarded_url,
                            Instant::now(),
                        );
                        shell.drop_media_images(dropped, cx);
                        shell.ensure_media_tick_loop(cx);
                        shell.notify_ui_only_changed(cx);
                    });
                })
                .detach();
            }
        }

        if started_any {
            self.ensure_media_tick_loop(cx);
            self.notify_ui_only_changed(cx);
        } else if !self.media.needs_active_tick() {
            self._media_tick_task = None;
        }
    }

    pub(super) fn reconcile_media_lifecycle(&mut self, cx: &mut Context<Self>) {
        let overview_or_blurred = self.state.overview_open || !self.window_active;
        let open_panels: HashSet<PanelId> = self.state.panels.keys().copied().collect();
        let visible_panels = if overview_or_blurred {
            HashSet::new()
        } else {
            self.visible_panel_ids()
        };
        if overview_or_blurred {
            self.last_visible_media.borrow_mut().clear();
        }
        // Panel-level lifecycle check (pre-paint): enforce open_panels / visible_panels /
        // overview_or_blurred without using stale pre-paint clip bounds! Clip-level viewport
        // visibility is enforced post-prepaint by `reconcile_media_with_visible_clips`.
        let dropped = self.media.reconcile_visibility(
            &open_panels,
            &visible_panels,
            None,
            overview_or_blurred,
        );
        self.drop_media_images(dropped, cx);
        if !self.media.needs_active_tick() {
            self._media_tick_task = None;
        }
    }

    pub(super) fn ensure_media_tick_loop(&mut self, cx: &mut Context<Self>) {
        if !self.media.needs_active_tick() {
            self._media_tick_task = None;
            return;
        }
        if self._media_tick_task.is_some() {
            return;
        }
        self._media_tick_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(MEDIA_TICK_INTERVAL).await;
                let keep_going = this
                    .update(cx, |shell, cx| {
                        let (changed, dropped) = shell.media.poll_tick(Instant::now());
                        shell.drop_media_images(dropped, cx);
                        if changed {
                            shell.notify_ui_only_changed(cx);
                        }
                        if shell.media.needs_active_tick() {
                            true
                        } else {
                            shell._media_tick_task = None;
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn visible_panel_ids(&self) -> HashSet<PanelId> {
        let mut visible = HashSet::new();
        let locus = self.state.current_locus();
        for &pid in &locus.main.panels {
            visible.insert(pid);
        }
        if locus.sidebar_open
            && let Some(sh) = locus.active_sidebar_hierarchy()
        {
            for &pid in &sh.panels {
                visible.insert(pid);
            }
        }
        visible
    }

    fn rss_article_blocks_for_panel(&self, panel_id: PanelId) -> Vec<DocBlock> {
        let Some(panel) = self.state.panels.get(&panel_id) else {
            return Vec::new();
        };
        let PanelState::RssArticle {
            article_id,
            unavailable: false,
        } = &panel.state
        else {
            return Vec::new();
        };
        let Some(detail) = self.state.store.rss_article_cache.get(article_id) else {
            return Vec::new();
        };
        let doc = detail.original_doc.as_ref().unwrap_or(&detail.reader_doc);
        doc.blocks.clone()
    }
}

fn collect_media_specs(panel_id: PanelId, blocks: &[DocBlock], out: &mut impl FnMut(MediaSpec)) {
    for b in blocks {
        match b {
            DocBlock::Media {
                media_id,
                kind,
                src_url,
                autoplay,
                muted,
                looping,
                ..
            } => {
                out(MediaSpec {
                    key: MediaKey::new(panel_id, media_id),
                    kind: *kind,
                    src_url: src_url.clone(),
                    muted: *muted,
                    looping: *looping,
                    autoplay: *autoplay,
                });
            }
            DocBlock::Quote { blocks, .. } | DocBlock::Card { blocks, .. } => {
                collect_media_specs(panel_id, blocks, out);
            }
            DocBlock::List { items, .. } => {
                for item in items {
                    collect_media_specs(panel_id, item, out);
                }
            }
            DocBlock::Columns { cols } => {
                for col in cols {
                    collect_media_specs(panel_id, col, out);
                }
            }
            _ => {}
        }
    }
}
