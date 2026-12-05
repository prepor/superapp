//! Live RSS runtime integration for `ShellState`:
//! - Hydration & article loading from `RssEngine`
//! - Auto-mark seen on focus/click + 650ms smart preview dwell on keyboard walk
//! - Session-restore guard (cold restore never marks restored articles seen)
//! - 10-second Bottom Bar Undo Global Alerts for Unsubscribe & OPML Import
//! - Live FTS5 / `@tag` filter query dispatch & root filter persistence

use crate::apps::PanelState;
use crate::effects::Effect;
use crate::panel::{PanelId, PanelKey};
use crate::rss_model::{RssArticleDetail, RssDiscoveredFeed, RssHydration, RssImportResult};
use crate::ui::{NavTarget, Tone};

use super::mail_ops::AUTO_READ_DWELL_MS;
use super::{GlobalAlertAction, ShellState};

/// 10-second actionable Undo window for feed Unsubscribe and OPML Import alerts.
pub const RSS_UNDO_WINDOW_MS: u64 = 10_000;

impl ShellState {
    /// Enables live RSS engine mode (clearing seeded demo RSS rows so real stores start empty).
    pub fn enable_live_rss(&mut self) {
        if !self.store.rss_live_mode {
            self.store.rss_live_mode = true;
            self.store.rss = RssHydration {
                active_filter: "@unseen".into(),
                persisted_filter: "@unseen".into(),
                ..Default::default()
            };
            self.store.rss_article_cache.clear();
        }
    }

    pub fn apply_rss_hydration(&mut self, mut hydration: RssHydration) {
        self.store.rss_live_mode = true;
        if hydration.db_rev > 0 && hydration.db_rev < self.store.rss.db_rev {
            return;
        }
        let first_sync = self.store.rss.db_rev == 0;
        let persisted = hydration.persisted_filter.clone();

        // Preserve any currently retained cursor article(s) per open panel filter (e.g. just marked
        // seen under `@unseen`) so the row stays anchored under the cursor until the user moves!
        let retained_by_panel: Vec<(String, String)> = self
            .panels
            .values()
            .filter_map(|p| match &p.state {
                PanelState::RssArticles { list, .. } => list
                    .retained_key
                    .as_ref()
                    .map(|k| (crate::rss_model::normalize_rss_filter_key(&list.filter_text), k.clone())),
                _ => None,
            })
            .collect();
        for (filter_key, key) in retained_by_panel {
            // Splice into matching per-filter slice if present
            if let Some(next_slice) = hydration.articles_by_filter.get_mut(&filter_key)
                && !next_slice.iter().any(|a| a.id == key)
            {
                let prev_slice = self.store.rss.articles_for_filter(&filter_key, true);
                if let Some((prev_idx, prev_art)) =
                    prev_slice.iter().enumerate().find(|(_, a)| a.id == key)
                    && hydration.feeds.iter().any(|f| f.id == prev_art.feed_id)
                {
                    let mut kept = prev_art.clone();
                    if let Some(detail) = self.store.rss_article_cache.get(&key) {
                        kept.seen = detail.seen;
                    }
                    let idx = prev_idx.min(next_slice.len());
                    next_slice.insert(idx, kept);
                }
            }
            // Also preserve in legacy `articles` list when active_filter matches
            if crate::rss_model::normalize_rss_filter_key(&hydration.active_filter) == filter_key
                && !hydration.articles.iter().any(|a| a.id == key)
                && let Some((prev_idx, prev_art)) = self
                    .store
                    .rss
                    .articles
                    .iter()
                    .enumerate()
                    .find(|(_, a)| a.id == key)
                && hydration.feeds.iter().any(|f| f.id == prev_art.feed_id)
            {
                let mut kept = prev_art.clone();
                if let Some(detail) = self.store.rss_article_cache.get(&key) {
                    kept.seen = detail.seen;
                }
                let idx = prev_idx.min(hydration.articles.len());
                hydration.articles.insert(idx, kept);
            }
        }

        // Prune cached articles belonging to feeds that are no longer subscribed (e.g. remote unsubscribe)
        // and mark open `rss.article` panels for those feeds unavailable!
        let subscribed_feeds: std::collections::HashSet<&str> =
            hydration.feeds.iter().map(|f| f.id.as_str()).collect();
        let removed_article_ids: Vec<String> = self
            .store
            .rss_article_cache
            .iter()
            .filter(|(_, d)| !subscribed_feeds.contains(d.feed_id.as_str()))
            .map(|(id, _)| id.clone())
            .collect();
        for aid in &removed_article_ids {
            self.store.rss_article_cache.remove(aid);
            for panel in self.panels.values_mut() {
                if let PanelState::RssArticle {
                    article_id,
                    unavailable,
                    ..
                } = &mut panel.state
                    && article_id == aid
                {
                    *unavailable = true;
                }
            }
        }

        self.store.rss = hydration;

        // On first hydration after startup, sync any root `rss.articles` panel with persisted filter
        // (without triggering auto-mark seen!), unless the panel's filter was explicitly restored
        // from a saved workspace layout snapshot.
        if first_sync && !self.restored_from_snapshot {
            for panel in self.panels.values_mut() {
                if let PanelState::RssArticles {
                    is_root_queue: true,
                    list,
                } = &mut panel.state
                    && list.filter_text != persisted
                {
                    list.set_filter(persisted.clone());
                }
            }
        }

        // Keep cached article detail `seen` flags aligned across ALL hydrated filter slices.
        for a in &self.store.rss.articles {
            if let Some(detail) = self.store.rss_article_cache.get_mut(&a.id) {
                detail.seen = a.seen;
            }
        }
        for slice in self.store.rss.articles_by_filter.values() {
            for a in slice {
                if let Some(detail) = self.store.rss_article_cache.get_mut(&a.id) {
                    detail.seen = a.seen;
                }
            }
        }
    }

    /// Returns deduplicated sorted filter strings of all open `rss.articles` panels so `RssEngine`
    /// keeps every panel's query slice hydrated independently (zero cross-panel clobbering!).
    pub fn open_rss_filters(&self) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        for p in self.panels.values() {
            if let PanelState::RssArticles { list, .. } = &p.state {
                set.insert(crate::rss_model::normalize_rss_filter_key(&list.filter_text));
            }
        }
        set.into_iter().collect()
    }

    /// Returns deduplicated sorted article IDs of all currently open `rss.article` panels so
    /// `RssEngine` reconciles ALL open articles on remote sync, mark-seen, and unsubscribe.
    pub fn open_rss_articles(&self) -> Vec<String> {
        let mut set = std::collections::BTreeSet::<String>::new();
        for p in self.panels.values() {
            if let PanelState::RssArticle { article_id, .. } = &p.state {
                set.insert(article_id.clone());
            }
        }
        set.into_iter().collect()
    }

    pub fn apply_rss_article_loaded(&mut self, detail: RssArticleDetail) {
        let aid = detail.id.clone();
        for panel in self.panels.values_mut() {
            if let PanelState::RssArticle {
                article_id,
                unavailable,
                ..
            } = &mut panel.state
                && *article_id == aid
            {
                *unavailable = false;
            }
        }
        self.store.rss_article_cache.insert(aid, detail);
    }

    pub fn apply_rss_article_missing(&mut self, article_id: String) {
        self.store.rss_article_cache.remove(&article_id);
        for panel in self.panels.values_mut() {
            if let PanelState::RssArticle {
                article_id: pid_aid,
                unavailable,
                ..
            } = &mut panel.state
                && *pid_aid == article_id
            {
                *unavailable = true;
            }
        }
    }

    pub fn apply_rss_subscribed(
        &mut self,
        panel_id: Option<PanelId>,
        feed_id: String,
        title: String,
    ) {
        if let Some(pid) = panel_id
            && let Some(panel) = self.panels.get_mut(&pid)
            && let PanelState::RssAddFeed {
                url_input,
                status,
                error,
                submitted,
                choices,
                ..
            } = &mut panel.state
        {
            url_input.clear();
            error.clear();
            choices.clear();
            *status = format!("Subscribed to {title}");
            *submitted = false;
        }
        let target = NavTarget::new(
            "rss.articles",
            format!("@unseen @feed_id:{feed_id}"),
            title,
        );
        if let Some(pid) = panel_id
            && self.panels.contains_key(&pid)
        {
            self.open_child_from(pid, target, false);
        } else {
            self.launch_into_new_locus(PanelKey::new(target.kind, target.arg));
        }
    }

    pub fn apply_rss_discovery_choices(
        &mut self,
        panel_id: Option<PanelId>,
        candidates: Vec<RssDiscoveredFeed>,
    ) {
        if let Some(pid) = panel_id
            && let Some(panel) = self.panels.get_mut(&pid)
            && let PanelState::RssAddFeed {
                status,
                error,
                submitted,
                choices,
                choices_list,
                ..
            } = &mut panel.state
        {
            error.clear();
            *status = format!("Found {} feeds at this website", candidates.len());
            *submitted = false;
            *choices = candidates;
            choices_list.clear_marks();
            choices_list.cursor_key = choices.first().map(|c| c.url.clone());
        }
    }

    pub fn apply_rss_subscribe_failed(&mut self, panel_id: Option<PanelId>, err: String) {
        if let Some(pid) = panel_id
            && let Some(panel) = self.panels.get_mut(&pid)
            && let PanelState::RssAddFeed {
                status,
                error,
                submitted,
                ..
            } = &mut panel.state
        {
            status.clear();
            *error = err;
            *submitted = false;
        }
    }

    pub fn apply_rss_opml_imported(
        &mut self,
        panel_id: Option<PanelId>,
        result: RssImportResult,
        now_ms: u64,
    ) {
        let summary = result.summary();
        if let Some(pid) = panel_id
            && let Some(panel) = self.panels.get_mut(&pid)
            && let PanelState::RssImport {
                status,
                error,
                submitted,
                ..
            } = &mut panel.state
        {
            error.clear();
            *status = summary.clone();
            *submitted = false;
        }
        if !result.added_feed_ids.is_empty() {
            let noun = if result.added == 1 { "feed" } else { "feeds" };
            self.push_rss_undo_alert(
                format!("Imported {} {noun}", result.added),
                GlobalAlertAction::UndoRssOpmlImport {
                    feed_ids: result.added_feed_ids,
                },
                now_ms,
            );
        }
    }

    pub fn apply_rss_effect_outcome(
        &mut self,
        effect_id: Option<u64>,
        ok: bool,
        message: String,
    ) {
        if let Some(eid) = effect_id {
            if ok {
                self.effects.mark_applied(eid);
            } else {
                self.effects.mark_failed(eid, message.clone());
            }
        }
        if !ok && !message.trim().is_empty() {
            self.push_global_alert(
                message,
                Tone::Alert,
                "Inspect",
                GlobalAlertAction::OpenEffects {
                    focus_effect_id: effect_id,
                },
                effect_id,
            );
        }
    }

    pub fn apply_rss_opml_failed(&mut self, panel_id: Option<PanelId>, err: String) {
        if let Some(pid) = panel_id
            && let Some(panel) = self.panels.get_mut(&pid)
            && let PanelState::RssImport {
                status,
                error,
                submitted,
                ..
            } = &mut panel.state
        {
            status.clear();
            *error = err;
            *submitted = false;
        }
    }

    pub(crate) fn push_rss_undo_alert(
        &mut self,
        message: String,
        action: GlobalAlertAction,
        now_ms: u64,
    ) {
        // Keep at most one active RSS undo alert of the same variant so the footer stays crisp.
        let is_unsub = matches!(action, GlobalAlertAction::UndoRssUnsubscribe { .. });
        self.global_alerts.retain(|a| {
            if is_unsub {
                !matches!(a.action, GlobalAlertAction::UndoRssUnsubscribe { .. })
            } else {
                !matches!(a.action, GlobalAlertAction::UndoRssOpmlImport { .. })
            }
        });
        let alert_id = self.push_global_alert(message, Tone::Neutral, "Undo", action, None);
        self.rss_undo_deadlines
            .push((alert_id, now_ms.saturating_add(RSS_UNDO_WINDOW_MS)));
    }

    /// Expires elapsed 10-second RSS Undo alerts (called on host tick alongside auto-read).
    pub fn tick_rss_undo_alerts(&mut self, now_ms: u64) -> bool {
        let mut expired = Vec::new();
        self.rss_undo_deadlines.retain(|&(aid, deadline)| {
            if now_ms >= deadline {
                expired.push(aid);
                false
            } else {
                true
            }
        });
        if expired.is_empty() {
            return false;
        }
        let before = self.global_alerts.len();
        self.global_alerts.retain(|a| !expired.contains(&a.id));
        self.global_alerts.len() != before
    }

    pub fn next_rss_undo_deadline_ms(&self) -> Option<u64> {
        self.rss_undo_deadlines.iter().map(|&(_, d)| d).min()
    }

    /// Queries the live RSS engine whenever an `rss.articles` filter changes, persisting the filter
    /// locally when editing the root reading queue (`arg == ""`).
    pub(crate) fn request_rss_live_filter_if_needed(&mut self, panel_id: PanelId) {
        if !self.store.rss_live_mode {
            return;
        }
        let req = self.panels.get(&panel_id).and_then(|p| match &p.state {
            PanelState::RssArticles {
                is_root_queue,
                list,
            } => Some((list.filter_text.clone(), *is_root_queue)),
            _ => None,
        });
        if let Some((filter, persist_filter)) = req {
            if persist_filter {
                self.store.rss.persisted_filter = filter.clone();
            }
            self.store.rss.active_filter = filter.clone();
            self.effects.push(Effect::RssQueryArticles {
                filter,
                persist_filter,
            });
        }
    }

    /// Returns the currently visible unread RSS article ID (focused or live Preview) unless the
    /// user explicitly marked it unread via `U` or is in fullscreen hiding Preview.
    pub fn active_unread_rss_article_id(&self) -> Option<String> {
        if self.overview_open || self.overlay != super::OverlayMode::None {
            return None;
        }
        let check_panel = |pid: PanelId| -> Option<String> {
            let p = self.panels.get(&pid)?;
            if let PanelState::RssArticle {
                article_id,
                unavailable: false,
                ..
            } = &p.state
            {
                if self.manual_unread_rss_article.as_deref() == Some(article_id.as_str()) {
                    return None;
                }
                if self.is_rss_article_unseen(article_id) {
                    return Some(article_id.clone());
                }
            }
            None
        };
        if let Some(fid) = self.focused_panel_id()
            && let Some(aid) = check_panel(fid)
        {
            return Some(aid);
        }
        if !self.is_fullscreen()
            && let Some(preview_id) = self.preview_panel_id()
            && let Some(aid) = check_panel(preview_id)
        {
            return Some(aid);
        }
        None
    }

    pub fn is_rss_article_unseen(&self, article_id: &str) -> bool {
        if let Some(a) = self.store.rss.find_article(article_id) {
            return !a.seen;
        }
        self.store
            .rss_article_cache
            .get(article_id)
            .is_some_and(|d| !d.seen)
    }

    pub fn note_active_rss_article_changed(&mut self, article_id: &str) {
        if self.manual_unread_rss_article.as_deref() != Some(article_id) {
            self.manual_unread_rss_article = None;
        }
        if let Some((ref pending_aid, _)) = self.pending_rss_auto_read
            && pending_aid != article_id
        {
            self.pending_rss_auto_read = None;
        }
    }

    pub fn schedule_rss_auto_read_dwell(&mut self, now_ms: u64) {
        if !self.has_user_interacted {
            self.pending_rss_auto_read = None;
            return;
        }
        match self.active_unread_rss_article_id() {
            Some(aid) => {
                let keep = self
                    .pending_rss_auto_read
                    .as_ref()
                    .is_some_and(|(cur, _)| *cur == aid);
                if !keep {
                    self.pending_rss_auto_read = Some((aid, now_ms));
                }
            }
            None => {
                self.pending_rss_auto_read = None;
            }
        }
    }

    pub fn next_rss_auto_read_deadline_ms(&self) -> Option<u64> {
        if !self.has_user_interacted {
            return None;
        }
        self.pending_rss_auto_read
            .as_ref()
            .map(|(_, started)| started.saturating_add(AUTO_READ_DWELL_MS))
    }

    pub fn tick_rss_auto_read(&mut self, now_ms: u64, window_active: bool) -> bool {
        if !self.has_user_interacted || !window_active {
            return false;
        }
        let Some((pending_aid, started_ms)) = self.pending_rss_auto_read.clone() else {
            return false;
        };
        if self.active_unread_rss_article_id().as_deref() != Some(pending_aid.as_str()) {
            self.pending_rss_auto_read = None;
            return false;
        }
        if now_ms.saturating_sub(started_ms) < AUTO_READ_DWELL_MS {
            return false;
        }
        self.pending_rss_auto_read = None;
        self.mark_rss_article_seen(&pending_aid)
    }

    /// Marks `article_id` seen optimistically, retains its cursor row under `@unseen` in any
    /// parent `rss.articles` panel, and emits `Effect::RssMarkSeen`.
    pub fn mark_rss_article_seen(&mut self, article_id: &str) -> bool {
        if self.manual_unread_rss_article.as_deref() == Some(article_id) {
            return false;
        }
        if !self.is_rss_article_unseen(article_id) {
            return false;
        }
        let mut feed_id = None;
        if let Some(a) = self
            .store
            .rss
            .articles
            .iter_mut()
            .find(|a| a.id == article_id)
        {
            a.seen = true;
            feed_id = Some(a.feed_id.clone());
        }
        for slice in self.store.rss.articles_by_filter.values_mut() {
            if let Some(a) = slice.iter_mut().find(|a| a.id == article_id) {
                a.seen = true;
                if feed_id.is_none() {
                    feed_id = Some(a.feed_id.clone());
                }
            }
        }
        if let Some(d) = self.store.rss_article_cache.get_mut(article_id) {
            d.seen = true;
            if feed_id.is_none() {
                feed_id = Some(d.feed_id.clone());
            }
        }
        if let Some(fid) = feed_id {
            crate::apps::rss::adjust_rss_unseen_delta(&mut self.store, &fid, -1);
        }
        crate::apps::rss::recompute_rss_unseen_counts(&mut self.store);

        // Keep newly-seen article visible under cursor in any open `rss.articles` list until cursor moves!
        for panel in self.panels.values_mut() {
            if let PanelState::RssArticles { list, .. } = &mut panel.state
                && list.cursor_key.as_deref() == Some(article_id)
                && !list.filter_text.trim().is_empty()
            {
                list.retained_key = Some(article_id.to_string());
            }
        }

        if self.store.rss_live_mode {
            self.effects.push(Effect::RssMarkSeen {
                article_ids: vec![article_id.to_string()],
                seen: true,
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::parse_superapp_panel_link;
    use crate::ui::Brick;

    #[test]
    fn rss_queue_oldest_first_dwell_click_toggle_unread_and_archive_work() {
        let mut state = ShellState::demo();
        state.launch_into_new_locus(PanelKey::new("rss.articles", ""));
        let list_pid = state.focused_panel_id().unwrap();
        assert_eq!(state.panel_app_name(list_pid), "RSS");

        // Default filter is @unseen, oldest first: Make room for reading (demo-art-1) leads;
        // Already on the bookshelf (demo-art-4, seen=true) is excluded.
        let view = state.panel_view(list_pid).unwrap();
        let rows = match &view.document.bricks[1] {
            Brick::ListView(vm) => &vm.rows,
            other => panic!("expected ListView, got {other:?}"),
        };
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].key, "demo-art-1");
        assert_eq!(rows[0].title, "Make room for reading");
        assert!(!rows.iter().any(|r| r.key == "demo-art-4"));

        // Enable user interaction + keyboard step down -> previews demo-art-2 WITHOUT immediate mark-seen.
        state.note_user_interaction(1_000);
        state.move_focused_selection(1, false);
        assert!(state.is_rss_article_unseen("demo-art-2"));
        assert!(state.preview_panel_id().is_some());

        // Rapid step before 650ms moves to demo-art-3 without marking demo-art-2 seen!
        state.tick_auto_read(1_300, true);
        assert!(state.is_rss_article_unseen("demo-art-2"));
        state.move_focused_selection(1, false);
        state.schedule_auto_read_dwell(1_350);
        assert!(state.is_rss_article_unseen("demo-art-2"));

        // Dwelling >= 650ms on demo-art-3 marks it seen AND retains it under cursor in @unseen!
        assert!(state.tick_auto_read(2_050, true));
        assert!(!state.is_rss_article_unseen("demo-art-3"));
        let view_retained = state.panel_view(list_pid).unwrap();
        let rows_retained = match &view_retained.document.bricks[1] {
            Brick::ListView(vm) => &vm.rows,
            _ => unreachable!(),
        };
        assert!(
            rows_retained.iter().any(|r| r.key == "demo-art-3"),
            "newly seen article must stay retained under cursor until cursor moves"
        );

        // Pressing U on the previewed article marks it unread again and suppresses immediate auto-re-read!
        let prev_pid = state.preview_panel_id().unwrap();
        state.run_panel_action(prev_pid, "rss.article.toggle_unread");
        assert!(state.is_rss_article_unseen("demo-art-3"));
        state.schedule_auto_read_dwell(2_100);
        assert!(!state.tick_auto_read(3_500, true));
        assert!(state.is_rss_article_unseen("demo-art-3"));

        // Clicking a video clip row marks it seen immediately and exposes Play/Pause (Y) + Show Original (O).
        state.click_listview_row(list_pid, "demo-art-5", false, false, false);
        assert!(!state.is_rss_article_unseen("demo-art-5"));
        let clip_pid = state.preview_panel_id().unwrap();
        let clip_view = state.panel_view(clip_pid).unwrap();
        assert!(clip_view.actions.iter().any(|a| a.id == "rss.article.toggle_media"));
        assert!(clip_view.actions.iter().any(|a| a.id == "rss.article.open_original"));
        state.run_panel_action(clip_pid, "rss.article.open_original");
        assert!(state
            .effects
            .recorded()
            .iter()
            .any(|e| matches!(e, Effect::OpenUrl { url } if url == "https://example.com/workshop/clip")));

        // Clearing filter reveals the full archive including Already on the bookshelf.
        state.list_filter_clear(list_pid);
        let archive_view = state.panel_view(list_pid).unwrap();
        let archive_rows = match &archive_view.document.bricks[1] {
            Brick::ListView(vm) => &vm.rows,
            _ => unreachable!(),
        };
        assert_eq!(archive_rows.len(), 6);
        assert!(archive_rows.iter().any(|r| r.key == "demo-art-4"));
    }

    #[test]
    fn rss_feeds_unsubscribe_undo_alert_and_discovery_and_links_work() {
        let mut state = ShellState::demo();
        state.note_user_interaction(5_000);
        state.launch_into_new_locus(PanelKey::new("rss.feeds", ""));
        let feeds_pid = state.focused_panel_id().unwrap();

        // Unsubscribing raises a 10s Bottom Bar Undo alert.
        state.run_panel_action(feeds_pid, "rss.feeds.unsubscribe");
        assert_eq!(state.store.rss.feeds.len(), 1);
        assert_eq!(state.global_alerts.len(), 1);
        let alert_id = state.global_alerts[0].id;
        assert!(matches!(
            state.global_alerts[0].action,
            GlobalAlertAction::UndoRssUnsubscribe { .. }
        ));

        // Clicking Undo emits RssSetFeedsSubscribed { subscribed: true }.
        state.trigger_global_alert(alert_id);
        assert!(state.global_alerts.is_empty());
        assert!(state.effects.recorded().iter().any(|e| matches!(
            e,
            Effect::RssSetFeedsSubscribed {
                subscribed: true,
                ..
            }
        )));

        // OPML import alert auto-expires after 10 seconds.
        state.apply_rss_opml_imported(
            None,
            RssImportResult {
                added: 2,
                existing: 1,
                skipped: 0,
                added_feed_ids: vec!["f1".into(), "f2".into()],
            },
            10_000,
        );
        assert_eq!(state.global_alerts.len(), 1);
        assert!(!state.tick_auto_read(19_999, true));
        assert_eq!(state.global_alerts.len(), 1);
        assert!(state.tick_auto_read(20_000, true));
        assert!(state.global_alerts.is_empty());

        // Deep link parsing supports all RSS panel kinds.
        assert_eq!(
            parse_superapp_panel_link("superapp://panel/rss.article/abc123"),
            Some(("rss.article".into(), "abc123".into()))
        );
        assert_eq!(
            parse_superapp_panel_link("superapp://panel/rss.feeds"),
            Some(("rss.feeds".into(), String::new()))
        );
    }

    #[test]
    fn multi_panel_filter_isolation_and_date_comparison_operators_work() {
        use std::collections::BTreeMap;
        use crate::rss_model::{RssArticleSummary, RssFeedSummary};

        let mut state = ShellState::demo();
        state.enable_live_rss();

        let a1 = RssArticleSummary {
            id: "a1".into(),
            feed_id: "f1".into(),
            feed_title: "Feed One".into(),
            title: "August Early".into(),
            author: "Alice".into(),
            url: "https://f1.example/1".into(),
            published_ms: 1_785_672_000_000, // 2026-08-02T12:00:00Z
            local_date: "2026-08-02".into(),
            snippet: "early".into(),
            seen: false,
        };
        let a2 = RssArticleSummary {
            id: "a2".into(),
            feed_id: "f2".into(),
            feed_title: "Feed Two".into(),
            title: "August Late".into(),
            author: "Bob".into(),
            url: "https://f2.example/2".into(),
            published_ms: 1_786_795_200_000, // 2026-08-15T12:00:00Z
            local_date: "2026-08-15".into(),
            snippet: "late".into(),
            seen: false,
        };
        // Positive UTC+2 (Europe/Berlin 2026-12-05 00:30 local == 2026-12-04T22:30Z): local_date MUST win!
        let a_berlin = RssArticleSummary {
            id: "a-berlin".into(),
            feed_id: "f1".into(),
            feed_title: "Feed One".into(),
            title: "Berlin Midnight".into(),
            author: "Alice".into(),
            url: "https://f1.example/berlin".into(),
            published_ms: 1_796_423_400_000, // 2026-12-04T22:30:00Z
            local_date: "2026-12-05".into(),
            snippet: "berlin".into(),
            seen: false,
        };
        // Negative UTC-8 (America/LA 2026-12-04 23:30 local == 2026-12-05T07:30Z): local_date MUST win!
        let a_la = RssArticleSummary {
            id: "a-la".into(),
            feed_id: "f2".into(),
            feed_title: "Feed Two".into(),
            title: "LA Midnight".into(),
            author: "Bob".into(),
            url: "https://f2.example/la".into(),
            published_ms: 1_796_455_800_000, // 2026-12-05T07:30:00Z
            local_date: "2026-12-04".into(),
            snippet: "la".into(),
            seen: false,
        };

        let mut by_filter = BTreeMap::new();
        by_filter.insert("@unseen".into(), vec![a1.clone(), a2.clone()]);
        by_filter.insert("@unseen @feed_id:f2".into(), vec![a2.clone()]);
        by_filter.insert("@date>2026-08-05".into(), vec![a2.clone()]);
        by_filter.insert("@date<=2026-08-05".into(), vec![a1.clone()]);
        by_filter.insert("@date:2026-12-05".into(), vec![a_berlin.clone()]);
        by_filter.insert("@date:2026-12-04".into(), vec![a_la.clone()]);

        state.apply_rss_hydration(RssHydration {
            feeds: vec![
                RssFeedSummary {
                    id: "f1".into(),
                    url: "https://f1.example/rss".into(),
                    title: "Feed One".into(),
                    unseen_count: 1,
                    checked_ms: None,
                    error: String::new(),
                    refreshing: false,
                },
                RssFeedSummary {
                    id: "f2".into(),
                    url: "https://f2.example/rss".into(),
                    title: "Feed Two".into(),
                    unseen_count: 1,
                    checked_ms: None,
                    error: String::new(),
                    refreshing: false,
                },
            ],
            // Even when `active_filter` is `@unseen @feed_id:f2`, panel A (`@unseen`) must still show BOTH rows!
            articles: vec![a2.clone()],
            articles_by_filter: by_filter,
            total_unseen: 2,
            active_filter: "@unseen @feed_id:f2".into(),
            persisted_filter: "@unseen".into(),
            refreshing: false,
            authors: vec!["Alice".into(), "Bob".into()],
            db_rev: 2,
        });

        // Open Panel A (`@unseen`) and Panel B (`@unseen @feed_id:f2`) simultaneously.
        state.launch_into_new_locus(PanelKey::new("rss.articles", ""));
        let pid_a = state.focused_panel_id().unwrap();
        state.open_child_from(
            pid_a,
            NavTarget::new("rss.articles", "@unseen @feed_id:f2", "Feed Two"),
            false,
        );
        let pid_b = state.focused_panel_id().unwrap();

        let rows_of = |st: &ShellState, pid: PanelId| -> Vec<String> {
            let v = st.panel_view(pid).unwrap();
            match &v.document.bricks[1] {
                Brick::ListView(vm) => vm.rows.iter().map(|r| r.key.clone()).collect(),
                _ => unreachable!(),
            }
        };
        assert_eq!(rows_of(&state, pid_a), vec!["a1", "a2"], "panel A must keep its own @unseen rows!");
        assert_eq!(rows_of(&state, pid_b), vec!["a2"], "panel B must show only f2 rows!");

        // Date comparison operators (> / <=) MUST compare chronologically, NOT as substrings!
        state.set_list_filter_text(pid_a, "@date>2026-08-05".into());
        assert_eq!(rows_of(&state, pid_a), vec!["a2"], "@date>2026-08-05 must keep 2026-08-15");
        state.set_list_filter_text(pid_a, "@date<=2026-08-05".into());
        assert_eq!(rows_of(&state, pid_a), vec!["a1"], "@date<=2026-08-05 must keep 2026-08-02");

        // Near-midnight local-timezone dates (both positive +02:00 and negative -08:00 offsets) MUST NOT be dropped!
        state.set_list_filter_text(pid_a, "@date:2026-12-05".into());
        assert_eq!(rows_of(&state, pid_a), vec!["a-berlin"], "+02:00 midnight article must match local day 2026-12-05");
        state.set_list_filter_text(pid_a, "@date:2026-12-04".into());
        assert_eq!(rows_of(&state, pid_a), vec!["a-la"], "-08:00 midnight article must match local day 2026-12-04");

        // Keyboard shortcuts (`r` Mark Read with multiselection, `u` Toggle Unread, `f` Feeds) MUST work!
        state.set_list_filter_text(pid_a, "@unseen".into());
        state.focus_panel(pid_a);
        state.move_focused_selection(1, true); // Shift+Down marks a1 and a2!
        assert!(state.focused_has_marks(), "Shift+Down must create multiselection");
        assert!(
            state.run_focused_shortcut("r", false),
            "lowercase 'r' shortcut must trigger Mark Read on multiselection!"
        );
        assert!(!state.focused_has_marks(), "Mark Read must clear multiselection marks");
        assert!(
            rows_of(&state, pid_a).is_empty(),
            "all multiselected @unseen articles must be marked read"
        );
        assert!(
            state.run_focused_shortcut("f", false),
            "lowercase 'f' shortcut must open Feeds!"
        );
        let feeds_pid = state.focused_panel_id().unwrap();
        assert_eq!(state.panels[&feeds_pid].key.kind, "rss.feeds");
    }
}
