//! Command launcher search, existing-panel detection, and launch targets.

use std::collections::{HashMap, HashSet};

use crate::apps::{LaunchTemplate, launch_catalog, launch_catalog_non_threads};
use crate::hierarchy::Hierarchy;
use crate::history::NavEventKind;
use crate::locus::{FocusRegion, Locus};
use crate::panel::{PanelId, PanelKey, PanelWidth};

use super::fuzzy::{
    PreparedQuery, score_launcher_entry_prepared, score_mail_thread_prepared,
};
use super::{ExistingMatch, LauncherItem, OverlayMode, ShellState};

const MAX_SEARCH_RESULTS: usize = 60;
const MAX_THREAD_TYPO_FALLBACK_SCAN: usize = 2_000;

impl ShellState {
    fn build_existing_maps(&self) -> (HashMap<&PanelKey, ExistingMatch>, HashMap<&str, ExistingMatch>) {
        let mut by_key = HashMap::new();
        let mut by_thread_id = HashMap::new();
        for (l_idx, locus) in self.loci.iter().enumerate() {
            for (is_main, h) in locus.all_hierarchies() {
                for (p_idx, &pid) in h.panels.iter().enumerate() {
                    if let Some(inst) = self.panels.get(&pid) {
                        let ex = ExistingMatch {
                            panel_id: pid,
                            locus_id: locus.id,
                            locus_index: l_idx,
                            hierarchy_id: h.id,
                            in_sidebar: !is_main,
                            descendant_count: h.panels.len().saturating_sub(p_idx + 1),
                        };
                        by_key.entry(&inst.key).or_insert_with(|| ex.clone());
                        if inst.key.kind == "mail.thread" {
                            by_thread_id
                                .entry(inst.key.arg.as_str())
                                .or_insert(ex);
                        }
                    }
                }
            }
        }
        (by_key, by_thread_id)
    }

    pub fn launcher_results(&self) -> Vec<LauncherItem> {
        let q = self.launcher_query.trim();
        let (existing_by_key, existing_threads) = self.build_existing_maps();

        let Some(pq) = PreparedQuery::new(q) else {
            let mut items: Vec<LauncherItem> = launch_catalog(&self.store)
                .into_iter()
                .map(|template| {
                    let is_fresh_terminal =
                        template.key.kind == "terminal.session" && template.key.arg == "new";
                    let existing = if is_fresh_terminal {
                        None
                    } else {
                        existing_by_key.get(&template.key).cloned()
                    };
                    LauncherItem { template, existing }
                })
                .collect();
            // Surface live open terminals right alongside "New Terminal" for instant switching.
            if self.store.terminal_supported {
                for (l_idx, locus) in self.loci.iter().enumerate() {
                    for (_, h) in locus.all_hierarchies() {
                        for &pid in &h.panels {
                            let Some(inst) = self.panels.get(&pid) else {
                                continue;
                            };
                            if !matches!(inst.state, crate::apps::PanelState::Terminal { .. }) {
                                continue;
                            }
                            let existing = existing_by_key.get(&inst.key).cloned();
                            let sub = crate::apps::terminal::panel_subtitle(&inst.state, &self.store);
                            items.push(LauncherItem {
                                template: LaunchTemplate {
                                    key: inst.key.clone(),
                                    title: self.panel_title(pid),
                                    kind_label: "Terminal".into(),
                                    subtitle: format!("{sub} · Locus {}", l_idx + 1),
                                    default_width: inst.max_width,
                                },
                                existing,
                            });
                        }
                    }
                }
            }
            return items;
        };

        // 1. Score non-thread catalog items (static apps, enabled custom panels, SQL tables) and
        //    any open non-thread workspace panels with full subsequence + typo matching.
        let mut non_thread_candidates = launch_catalog_non_threads(&self.store);
        let mut seen_keys: HashSet<PanelKey> = non_thread_candidates
            .iter()
            .map(|tpl| tpl.key.clone())
            .collect();

        // Also surface any open workspace panel not already in the static catalog (e.g. open
        // transient panels, agent sessions, effect details) so ⌘K can always jump to it.
        // Skip open `mail.thread` panels that already exist in hydrated mail threads (scored below
        // without allocating a 10k-entry HashSet).
        for locus in &self.loci {
            for (_, h) in locus.all_hierarchies() {
                for &pid in &h.panels {
                    let Some(inst) = self.panels.get(&pid) else {
                        continue;
                    };
                    if !self.store.terminal_supported
                        && matches!(inst.state, crate::apps::PanelState::Terminal { .. })
                    {
                        continue;
                    }
                    if inst.key.kind == "mail.thread" {
                        let in_store = if self.store.mail_live_mode {
                            self.store.mail.threads.iter().any(|t| t.id == inst.key.arg)
                        } else {
                            self.store
                                .threads
                                .iter()
                                .any(|t| !t.archived && t.id == inst.key.arg)
                        };
                        if in_store {
                            continue;
                        }
                    }
                    if seen_keys.insert(inst.key.clone()) {
                        let subtitle = if matches!(inst.state, crate::apps::PanelState::Terminal { .. }) {
                            crate::apps::terminal::panel_subtitle(&inst.state, &self.store)
                        } else {
                            format!("Open panel · {}", inst.key.display())
                        };
                        non_thread_candidates.push(LaunchTemplate {
                            key: inst.key.clone(),
                            title: self.panel_title(pid),
                            kind_label: self.panel_app_name(pid),
                            subtitle,
                            default_width: inst.max_width,
                        });
                    }
                }
            }
        }

        let base_order_offset = non_thread_candidates.len();
        let mut scored: Vec<(i32, usize, LauncherItem)> = non_thread_candidates
            .into_iter()
            .enumerate()
            .filter_map(|(idx, template)| {
                let existing = existing_by_key.get(&template.key).cloned();
                let key_display = template.key.display();
                let score = score_launcher_entry_prepared(
                    &pq,
                    &template.title,
                    &template.kind_label,
                    &key_display,
                    &template.subtitle,
                    existing.is_some(),
                    true,
                )?;
                Some((score, idx, LauncherItem { template, existing }))
            })
            .collect();

        // 2. Stream directly over hydrated mail threads WITHOUT allocating `LaunchTemplate` or
        //    formatting subtitles for non-matching threads!
        if self.store.mail_live_mode {
            let mut thread_hits: Vec<(i32, usize)> = Vec::new();
            for (ti, t) in self.store.mail.threads.iter().enumerate() {
                let is_existing = existing_threads.contains_key(t.id.as_str());
                if let Some(score) = score_mail_thread_prepared(
                    &pq,
                    &t.subject,
                    &t.from_name,
                    &t.from_email,
                    t.folder.title(),
                    is_existing,
                    false,
                ) {
                    thread_hits.push((score, ti));
                }
            }
            // Only run typo fallback on recent threads if subsequence search returned few hits.
            if thread_hits.len() < MAX_SEARCH_RESULTS && pq.has_typo_eligible_token() {
                let matched_set: HashSet<usize> = thread_hits.iter().map(|&(_, i)| i).collect();
                for (ti, t) in self
                    .store
                    .mail
                    .threads
                    .iter()
                    .take(MAX_THREAD_TYPO_FALLBACK_SCAN)
                    .enumerate()
                {
                    if matched_set.contains(&ti) {
                        continue;
                    }
                    let is_existing = existing_threads.contains_key(t.id.as_str());
                    if let Some(score) = score_mail_thread_prepared(
                        &pq,
                        &t.subject,
                        &t.from_name,
                        &t.from_email,
                        t.folder.title(),
                        is_existing,
                        true,
                    ) {
                        thread_hits.push((score, ti));
                    }
                }
            }
            thread_hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            thread_hits.truncate(MAX_SEARCH_RESULTS);
            for (score, ti) in thread_hits {
                let t = &self.store.mail.threads[ti];
                let existing = existing_threads.get(t.id.as_str()).cloned();
                let template = LaunchTemplate {
                    key: PanelKey::new("mail.thread", &t.id),
                    title: t.subject.clone(),
                    kind_label: "Thread".into(),
                    subtitle: format!("{} · {} · {}", t.from_name, t.folder.title(), t.time_label),
                    default_width: PanelWidth::new(6),
                };
                scored.push((
                    score,
                    base_order_offset + ti,
                    LauncherItem { template, existing },
                ));
            }
        } else {
            let mut thread_hits: Vec<(i32, usize)> = Vec::new();
            for (ti, t) in self.store.threads.iter().enumerate() {
                if t.archived {
                    continue;
                }
                let is_existing = existing_threads.contains_key(t.id.as_str());
                if let Some(score) = score_mail_thread_prepared(
                    &pq,
                    &t.subject,
                    &t.from_name,
                    &t.from_email,
                    "Inbox",
                    is_existing,
                    true,
                ) {
                    thread_hits.push((score, ti));
                }
            }
            thread_hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            thread_hits.truncate(MAX_SEARCH_RESULTS);
            for (score, ti) in thread_hits {
                let t = &self.store.threads[ti];
                let existing = existing_threads.get(t.id.as_str()).cloned();
                let template = LaunchTemplate {
                    key: PanelKey::new("mail.thread", &t.id),
                    title: t.subject.clone(),
                    kind_label: "Thread".into(),
                    subtitle: format!("{} · {}", t.from_name, t.time),
                    default_width: PanelWidth::new(6),
                };
                scored.push((
                    score,
                    base_order_offset + ti,
                    LauncherItem { template, existing },
                ));
            }
        }

        // 3. Also score subscribed RSS feeds & currently hydrated RSS articles for instant ⌘K jump.
        let rss_base_offset = base_order_offset + 100_000;
        for (fi, f) in self.store.rss.feeds.iter().enumerate() {
            let key = PanelKey::new("rss.articles", format!("@unseen @feed_id:{}", f.id));
            if seen_keys.contains(&key) {
                continue;
            }
            let existing = existing_by_key.get(&key).cloned();
            let key_display = key.display();
            let subtitle = if f.unseen_count > 0 {
                format!("{} unseen · {}", f.unseen_count, f.url)
            } else {
                f.url.clone()
            };
            if let Some(score) = score_launcher_entry_prepared(
                &pq,
                &f.title,
                "RSS Feed",
                &key_display,
                &subtitle,
                existing.is_some(),
                true,
            ) {
                let template = LaunchTemplate {
                    key,
                    title: f.title.clone(),
                    kind_label: "RSS Feed".into(),
                    subtitle,
                    default_width: PanelWidth::new(5),
                };
                scored.push((
                    score,
                    rss_base_offset + fi,
                    LauncherItem { template, existing },
                ));
            }
        }
        let rss_art_offset = rss_base_offset + self.store.rss.feeds.len() + 1;
        for (ai, a) in self.store.rss.articles.iter().enumerate() {
            let key = PanelKey::new("rss.article", &a.id);
            if seen_keys.contains(&key) {
                continue;
            }
            let existing = existing_by_key.get(&key).cloned();
            let key_display = key.display();
            let subtitle = if a.author.is_empty() {
                a.feed_title.clone()
            } else {
                format!("{} · {}", a.feed_title, a.author)
            };
            if let Some(score) = score_launcher_entry_prepared(
                &pq,
                &a.title,
                "RSS Article",
                &key_display,
                &subtitle,
                existing.is_some(),
                false,
            ) {
                let template = LaunchTemplate {
                    key,
                    title: a.title.clone(),
                    kind_label: "RSS Article".into(),
                    subtitle,
                    default_width: PanelWidth::new(6),
                };
                scored.push((
                    score,
                    rss_art_offset + ai,
                    LauncherItem { template, existing },
                ));
            }
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.truncate(MAX_SEARCH_RESULTS);
        scored.into_iter().map(|(_, _, item)| item).collect()
    }

    pub(super) fn find_existing_by_key(&self, key: &PanelKey) -> Option<ExistingMatch> {
        for (l_idx, locus) in self.loci.iter().enumerate() {
            for (is_main, h) in locus.all_hierarchies() {
                for (p_idx, &pid) in h.panels.iter().enumerate() {
                    if let Some(inst) = self.panels.get(&pid)
                        && inst.key == *key
                    {
                        return Some(ExistingMatch {
                            panel_id: pid,
                            locus_id: locus.id,
                            locus_index: l_idx,
                            hierarchy_id: h.id,
                            in_sidebar: !is_main,
                            descendant_count: h.panels.len().saturating_sub(p_idx + 1),
                        });
                    }
                }
            }
        }
        None
    }

    pub fn launch_into_main(&mut self, key: PanelKey) {
        if key.kind == "notes.new" {
            self.overlay = OverlayMode::None;
            self.launcher_query.clear();
            let _ = self.launch_new_note(false, true);
            return;
        }
        self.blur_all_list_filters(None);
        self.fullscreen_panel = None;
        let note_to_load = (key.kind == "notes.editor").then(|| key.arg.clone());
        let pid = self.spawn_panel(key);
        let h_id = self.alloc_hierarchy_id();
        let h = Hierarchy::new(h_id, pid);
        let locus = self.current_locus_mut();
        locus.replace_main(h);
        locus.focus_region = FocusRegion::Main;
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.request_sql_row_detail_for_panel(pid);
        if let Some(nid) = note_to_load {
            self.request_note_load_if_needed(&nid);
        }
        self.sync_files_panels();
        self.ensure_focused_files_dir_preview();
        self.record_current_nav(NavEventKind::OpenedPanel);
    }

    pub(super) fn launch_into_sidebar_id(&mut self, key: PanelKey, focus_sidebar: bool) -> PanelId {
        if key.kind == "notes.new" {
            self.overlay = OverlayMode::None;
            self.launcher_query.clear();
            return self.launch_new_note(true, focus_sidebar);
        }
        self.blur_all_list_filters(None);
        self.fullscreen_panel = None;
        let note_to_load = (key.kind == "notes.editor").then(|| key.arg.clone());
        let pid = self.spawn_panel(key);
        let h_id = self.alloc_hierarchy_id();
        let h = Hierarchy::new(h_id, pid);
        let locus = self.current_locus_mut();
        let was_empty = locus.sidebar.is_empty();
        // When parking (`focus_sidebar == false`), preserve the active sidebar hierarchy so
        // focus is never stolen if the user is currently working in the Sidebar.
        let activate = focus_sidebar || was_empty;
        locus.push_sidebar_hierarchy(h, activate);
        locus.sidebar_open = true;
        if focus_sidebar {
            locus.focus_region = FocusRegion::Sidebar;
        }
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.request_sql_row_detail_for_panel(pid);
        if let Some(nid) = note_to_load {
            self.request_note_load_if_needed(&nid);
        }
        self.sync_files_panels();
        if focus_sidebar {
            self.record_current_nav(NavEventKind::OpenedPanel);
        }
        pid
    }

    pub fn launch_into_sidebar(&mut self, key: PanelKey, focus_sidebar: bool) {
        let _ = self.launch_into_sidebar_id(key, focus_sidebar);
    }

    pub(super) fn launch_into_new_locus_id(&mut self, key: PanelKey) -> PanelId {
        if key.kind == "notes.new" {
            self.overlay = OverlayMode::None;
            self.launcher_query.clear();
            return self.launch_new_note(false, true);
        }
        self.blur_all_list_filters(None);
        self.fullscreen_panel = None;
        let note_to_load = (key.kind == "notes.editor").then(|| key.arg.clone());
        let pid = self.spawn_panel(key);
        let h_id = self.alloc_hierarchy_id();
        let l_id = self.alloc_locus_id();
        let locus = Locus::new(l_id, Hierarchy::new(h_id, pid));
        self.loci.push(locus);
        let new_idx = self.loci.len() - 1;
        self.set_active_locus(new_idx);
        self.touch_active_locus_mru();
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.request_sql_row_detail_for_panel(pid);
        if let Some(nid) = note_to_load {
            self.request_note_load_if_needed(&nid);
        }
        self.sync_files_panels();
        self.ensure_focused_files_dir_preview();
        self.record_current_nav(NavEventKind::ExtractedToLocus);
        pid
    }

    pub fn launch_into_new_locus(&mut self, key: PanelKey) {
        let _ = self.launch_into_new_locus_id(key);
    }

    pub fn switch_to_existing_panel(&mut self, panel_id: PanelId) {
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.focus_panel(panel_id);
    }

    pub fn launcher_move_existing_to_sidebar(&mut self, panel_id: PanelId) {
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.move_panel_to_current_sidebar(panel_id);
    }
}
