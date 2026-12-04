//! Command launcher search, existing-panel detection, and launch targets.

use std::collections::HashSet;

use crate::apps::{LaunchTemplate, launch_catalog, launch_catalog_for_search};
use crate::hierarchy::Hierarchy;
use crate::history::NavEventKind;
use crate::locus::{FocusRegion, Locus};
use crate::panel::{PanelId, PanelKey};

use super::fuzzy::score_launcher_entry;
use super::{ExistingMatch, LauncherItem, OverlayMode, ShellState};

const MAX_SEARCH_RESULTS: usize = 60;

impl ShellState {
    pub fn launcher_results(&self) -> Vec<LauncherItem> {
        let q = self.launcher_query.trim();
        if q.is_empty() {
            return launch_catalog(&self.store)
                .into_iter()
                .map(|template| {
                    let existing = self.find_existing_by_key(&template.key);
                    LauncherItem { template, existing }
                })
                .collect();
        }

        let mut candidates = launch_catalog_for_search(&self.store);
        let mut seen_keys: HashSet<PanelKey> =
            candidates.iter().map(|tpl| tpl.key.clone()).collect();

        // Also surface any open workspace panel not already in the static catalog (e.g. open files,
        // contacts, account setup, effect details, or live agent sessions) so ⌘K can always jump to it.
        for locus in &self.loci {
            for (_, h) in locus.all_hierarchies() {
                for &pid in &h.panels {
                    let Some(inst) = self.panels.get(&pid) else {
                        continue;
                    };
                    if seen_keys.insert(inst.key.clone()) {
                        candidates.push(LaunchTemplate {
                            key: inst.key.clone(),
                            title: self.panel_title(pid),
                            kind_label: self.panel_app_name(pid),
                            subtitle: format!("Open panel · {}", inst.key.display()),
                            default_width: inst.max_width,
                        });
                    }
                }
            }
        }

        let mut scored: Vec<(i32, usize, LauncherItem)> = candidates
            .into_iter()
            .enumerate()
            .filter_map(|(idx, template)| {
                let existing = self.find_existing_by_key(&template.key);
                let key_display = template.key.display();
                let score = score_launcher_entry(
                    q,
                    &template.title,
                    &template.kind_label,
                    &key_display,
                    &template.subtitle,
                    existing.is_some(),
                )?;
                Some((score, idx, LauncherItem { template, existing }))
            })
            .collect();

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
        self.blur_all_list_filters(None);
        self.fullscreen_panel = None;
        let pid = self.spawn_panel(key);
        let h_id = self.alloc_hierarchy_id();
        let h = Hierarchy::new(h_id, pid);
        let locus = self.current_locus_mut();
        locus.replace_main(h);
        locus.focus_region = FocusRegion::Main;
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.request_sql_row_detail_for_panel(pid);
        self.record_current_nav(NavEventKind::OpenedPanel);
    }

    pub(super) fn launch_into_sidebar_id(&mut self, key: PanelKey, focus_sidebar: bool) -> PanelId {
        self.blur_all_list_filters(None);
        self.fullscreen_panel = None;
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
        if focus_sidebar {
            self.record_current_nav(NavEventKind::OpenedPanel);
        }
        pid
    }

    pub fn launch_into_sidebar(&mut self, key: PanelKey, focus_sidebar: bool) {
        let _ = self.launch_into_sidebar_id(key, focus_sidebar);
    }

    pub(super) fn launch_into_new_locus_id(&mut self, key: PanelKey) -> PanelId {
        self.blur_all_list_filters(None);
        self.fullscreen_panel = None;
        let pid = self.spawn_panel(key);
        let h_id = self.alloc_hierarchy_id();
        let l_id = self.alloc_locus_id();
        let locus = Locus::new(l_id, Hierarchy::new(h_id, pid));
        self.loci.push(locus);
        self.active_locus = self.loci.len() - 1;
        self.touch_active_locus_mru();
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.request_sql_row_detail_for_panel(pid);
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
