//! Layout projection, Sidebar view info, Panel Context provenance, and Shared Footer snapshot.

use crate::layout::{LayoutConfig, StageLayout, compute_stage_layout};
use crate::locus::FocusRegion;
use crate::panel::{ChildRef, PanelContext, PanelId, PanelRef, PanelWidth};

use super::{FooterSnapshot, ShellState, SidebarHierarchyTab, SidebarViewInfo};

impl ShellState {
    /// Information needed to render the live right 1/3 Sidebar for any Locus.
    pub fn sidebar_view_info_for_locus(
        &self,
        locus_idx: usize,
        force_open: bool,
    ) -> Option<SidebarViewInfo> {
        let locus = self.loci.get(locus_idx)?;
        if (!locus.sidebar_open && !force_open) || locus.sidebar.is_empty() {
            return None;
        }
        let h = locus.active_sidebar_hierarchy()?;
        let active_panel = h.focused_panel()?;
        let left_parent = h
            .parent_of(active_panel)
            .map(|pid| (pid, self.panel_title(pid)));
        let right_child = h
            .child_of(active_panel)
            .map(|(cid, _)| (cid, self.panel_title(cid)));

        let tabs = locus
            .sidebar
            .iter()
            .enumerate()
            .map(|(idx, sh)| SidebarHierarchyTab {
                id: sh.id,
                index: idx,
                label: sh
                    .root()
                    .map(|pid| self.panel_title(pid))
                    .unwrap_or_else(|| "empty".into()),
                depth: sh.len(),
                is_active: idx == locus.active_sidebar,
            })
            .collect();

        Some(SidebarViewInfo {
            active_panel,
            active_hierarchy_id: h.id,
            is_focused: locus_idx == self.active_locus
                && locus.focus_region == FocusRegion::Sidebar,
            left_parent,
            right_child,
            depth_index: h.focused_index,
            depth_len: h.len(),
            tabs,
        })
    }

    /// Information needed to render the live right 1/3 Sidebar of the active Locus.
    pub fn sidebar_view_info(&self) -> Option<SidebarViewInfo> {
        self.sidebar_view_info_for_locus(self.active_locus, false)
    }

    pub fn compute_layout_for_locus(
        &self,
        locus_idx: usize,
        viewport_width: f32,
        force_sidebar_open: Option<bool>,
        ensure_focus_visible: bool,
    ) -> StageLayout {
        let Some(locus) = self.loci.get(locus_idx) else {
            return compute_stage_layout(
                viewport_width,
                force_sidebar_open.unwrap_or(false),
                &[],
                0,
                None,
                0.0,
                ensure_focus_visible,
                LayoutConfig::default(),
            );
        };
        let h = &locus.main;
        let widths: Vec<PanelWidth> = h
            .panels
            .iter()
            .map(|id| {
                self.panels
                    .get(id)
                    .map(|p| p.max_width)
                    .unwrap_or(PanelWidth::new(5))
            })
            .collect();

        compute_stage_layout(
            viewport_width,
            force_sidebar_open.unwrap_or(locus.sidebar_open),
            &widths,
            h.focused_index,
            h.preview_index(),
            locus.camera_x,
            ensure_focus_visible,
            LayoutConfig::default(),
        )
    }

    pub fn compute_layout(&self, viewport_width: f32, ensure_focus_visible: bool) -> StageLayout {
        self.compute_layout_for_locus(
            self.safe_active_locus_idx(),
            viewport_width,
            None,
            ensure_focus_visible,
        )
    }

    /// Snaps / updates `camera_x` minimally so the focused Main panel (and preview)
    /// are 100% visible on screen. Called ONLY on focus/open/resize/sidebar-toggle.
    pub fn ensure_focus_visible(&mut self, viewport_width: f32) -> f32 {
        let layout = self.compute_layout(viewport_width, true);
        self.current_locus_mut().camera_x = layout.camera_x;
        layout.camera_x
    }

    /// Manual horizontal scroll in Main area — pans freely across `0..=max_scroll`.
    pub fn scroll_stage_by(&mut self, delta_x: f32, viewport_width: f32) -> f32 {
        let layout = self.compute_layout(viewport_width, false);
        let delta = if delta_x.is_finite() { delta_x } else { 0.0 };
        let next = (self.current_locus().camera_x + delta).clamp(0.0, layout.max_scroll);
        self.current_locus_mut().camera_x = next;
        next
    }

    pub fn build_panel_context(&self, panel_id: PanelId) -> Option<PanelContext> {
        let view = self.panel_view(panel_id)?;
        let (l_idx, side, _) = self.locate_panel(panel_id)?;
        let h = self.hierarchy_at(l_idx, side)?;
        let parent = h.parent_of(panel_id).and_then(|pid| {
            let inst = self.panels.get(&pid)?;
            Some(PanelRef {
                id: pid,
                key: inst.key.clone(),
                title: inst.title(&self.store, &self.effects),
            })
        });
        let child = h.child_of(panel_id).and_then(|(cid, is_preview)| {
            let inst = self.panels.get(&cid)?;
            Some(ChildRef {
                id: cid,
                key: inst.key.clone(),
                title: inst.title(&self.store, &self.effects),
                is_preview,
            })
        });

        let extra_sections = self
            .panels
            .get(&panel_id)
            .map(|p| p.context_sections(&self.store))
            .unwrap_or_default();

        Some(PanelContext {
            panel_id,
            key: view.key,
            kind_label: view.kind_label,
            title: view.title,
            about: view.about,
            width_units: view.max_width.units(),
            parent,
            child,
            sql_queries: view.sql_queries,
            extra_sections,
            available_actions: view.actions,
        })
    }

    pub fn focused_context(&self) -> Option<PanelContext> {
        self.focused_panel_id()
            .and_then(|pid| self.build_panel_context(pid))
    }

    /// True when the focused panel is a ListView with one or more multiselected (`marked`) rows.
    /// During multiselection, single-item Preview actions are hidden & disabled.
    pub fn focused_has_marks(&self) -> bool {
        self.focused_panel_id()
            .and_then(|id| self.panels.get(&id))
            .and_then(|p| p.list_state())
            .is_some_and(|ls| ls.marked_count() > 0)
    }

    pub fn footer_snapshot(&self) -> FooterSnapshot {
        let focused_view = self.focused_panel_id().and_then(|id| self.panel_view(id));
        let suppress_preview = self.focused_has_marks();
        let preview_view = if suppress_preview {
            None
        } else {
            self.preview_panel_id().and_then(|id| self.panel_view(id))
        };

        FooterSnapshot {
            focused_actions: focused_view.map(|v| v.actions).unwrap_or_default(),
            has_preview: preview_view.is_some(),
            preview_actions: preview_view.map(|v| v.actions).unwrap_or_default(),
            global_alerts: self.global_alerts.clone(),
        }
    }
}
