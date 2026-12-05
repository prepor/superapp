//! Focus transitions, Sidebar in-place navigation, child opening, and panel closing.

use crate::effects::Effect;
use crate::hierarchy::{Hierarchy, HierarchyId};
use crate::history::NavEventKind;
use crate::locus::FocusRegion;
use crate::panel::{PanelId, PanelKey};
use crate::ui::NavTarget;

use super::{OverlayMode, ShellState};

impl ShellState {
    pub fn toggle_overview(&mut self) {
        self.blur_all_list_filters(None);
        self.overview_open = !self.overview_open;
        if self.overview_open {
            self.overlay = OverlayMode::None;
            self.fullscreen_panel = None;
        } else {
            self.reconcile_visible_panels_hydration();
        }
        self.reconcile_panel_approval_alerts();
    }

    pub fn toggle_sidebar(&mut self) {
        let next = !self.current_locus().sidebar_open;
        self.set_sidebar_open(next);
    }

    pub fn set_sidebar_open(&mut self, open: bool) {
        self.blur_all_list_filters(None);
        self.fullscreen_panel = None;
        let l = self.current_locus_mut();
        if !open && l.main.is_empty() && !l.sidebar.is_empty() {
            // Locus survival invariant: never trap the user on an empty blank stage.
            l.sidebar_open = true;
            l.focus_region = FocusRegion::Sidebar;
            return;
        }
        l.sidebar_open = open;
        if !l.sidebar_open {
            l.focus_region = FocusRegion::Main;
        } else if l.main.is_empty() && !l.sidebar.is_empty() {
            l.focus_region = FocusRegion::Sidebar;
        }
        self.pause_hidden_files_media();
        self.reconcile_visible_panels_hydration();
        self.reconcile_panel_approval_alerts();
    }

    pub fn toggle_sidebar_focus(&mut self) {
        self.blur_all_list_filters(None);
        self.fullscreen_panel = None;
        let l = self.current_locus_mut();
        if !l.sidebar_open || l.sidebar.is_empty() {
            l.focus_region = FocusRegion::Main;
            return;
        }
        if l.main.is_empty() {
            l.focus_region = FocusRegion::Sidebar;
            return;
        }
        l.focus_region = match l.focus_region {
            FocusRegion::Main => FocusRegion::Sidebar,
            FocusRegion::Sidebar => FocusRegion::Main,
        };
        if !self.is_focus_in_sidebar() {
            self.ensure_focused_files_dir_preview();
        }
        self.mark_focused_thread_read_if_mail();
        self.record_current_nav(NavEventKind::FocusedPanel);
    }

    pub fn focus_sidebar(&mut self) {
        let can = self.current_locus().sidebar_open && !self.current_locus().sidebar.is_empty();
        if can {
            self.blur_all_list_filters(None);
            self.fullscreen_panel = None;
            self.current_locus_mut().focus_region = FocusRegion::Sidebar;
            self.mark_focused_thread_read_if_mail();
            self.record_current_nav(NavEventKind::FocusedPanel);
        }
    }

    pub fn activate_sidebar_hierarchy_id(&mut self, id: HierarchyId) {
        let activated = {
            let l = self.current_locus_mut();
            if l.activate_sidebar_id(id) {
                l.sidebar_open = true;
                l.focus_region = FocusRegion::Sidebar;
                true
            } else {
                false
            }
        };
        if activated {
            self.fullscreen_panel = None;
            self.blur_all_list_filters(None);
            self.pause_hidden_files_media();
            self.mark_focused_thread_read_if_mail();
            self.record_current_nav(NavEventKind::SwitchedHierarchy);
        }
    }

    pub fn activate_sidebar_index(&mut self, idx: usize) {
        let activated = {
            let l = self.current_locus_mut();
            if l.activate_sidebar_index(idx) {
                l.sidebar_open = true;
                l.focus_region = FocusRegion::Sidebar;
                true
            } else {
                false
            }
        };
        if activated {
            self.fullscreen_panel = None;
            self.blur_all_list_filters(None);
            self.pause_hidden_files_media();
            self.mark_focused_thread_read_if_mail();
            self.record_current_nav(NavEventKind::SwitchedHierarchy);
        }
    }

    pub fn cycle_sidebar_hierarchy(&mut self, delta: isize) {
        if self.current_locus_mut().cycle_sidebar_hierarchy(delta) {
            self.fullscreen_panel = None;
            self.blur_all_list_filters(None);
            self.current_locus_mut().sidebar_open = true;
            self.current_locus_mut().focus_region = FocusRegion::Sidebar;
            self.pause_hidden_files_media();
            self.mark_focused_thread_read_if_mail();
            self.record_current_nav(NavEventKind::SwitchedHierarchy);
        }
    }

    /// Steps horizontally through the active Sidebar hierarchy's parent <-> child chain
    /// (used by desktop trackpad horizontal swipe / `Shift+Wheel` gesture over Sidebar).
    /// Preserves Main focus if Main is currently focused; focuses the stepped panel if Sidebar is focused.
    pub fn step_sidebar_depth(&mut self, forward: bool) -> bool {
        let was_in_sidebar = self.is_focus_in_sidebar();
        let target_pid = {
            let locus = self.current_locus();
            if !locus.sidebar_open {
                return false;
            }
            let Some(h) = locus.active_sidebar_hierarchy() else {
                return false;
            };
            let Some(active_pid) = h.focused_panel() else {
                return false;
            };
            if forward {
                h.child_of(active_pid).map(|(cid, _)| cid)
            } else {
                h.parent_of(active_pid)
            }
        };

        let Some(pid) = target_pid else {
            return false;
        };

        if was_in_sidebar {
            self.focus_panel(pid);
        } else if let Some(h) = self.current_locus_mut().active_sidebar_hierarchy_mut() {
            h.focus_panel(pid);
        }
        true
    }

    /// Jumps directly to panel index `depth_idx` inside the active Sidebar hierarchy
    /// (used when clicking/tapping the top depth dots inside the Sidebar).
    pub fn focus_sidebar_depth(&mut self, depth_idx: usize) -> bool {
        let pid = self
            .current_locus()
            .active_sidebar_hierarchy()
            .and_then(|h| h.panels.get(depth_idx).copied());
        if let Some(pid) = pid {
            self.focus_panel(pid);
            true
        } else {
            false
        }
    }

    pub fn focus_panel(&mut self, panel_id: PanelId) {
        self.focus_panel_internal(panel_id, true, true);
    }

    pub(super) fn focus_panel_internal(
        &mut self,
        panel_id: PanelId,
        record_nav: bool,
        auto_preview_files: bool,
    ) {
        let Some((l_idx, side, _)) = self.locate_panel(panel_id) else {
            return;
        };
        if self.fullscreen_panel != Some(panel_id) {
            self.fullscreen_panel = None;
        }
        self.blur_all_list_filters(Some(panel_id));
        self.set_active_locus(l_idx);
        let locus = &mut self.loci[l_idx];
        match side {
            None => {
                locus.focus_region = FocusRegion::Main;
                locus.main.focus_panel(panel_id);
            }
            Some(s_idx) => {
                locus.sidebar_open = true;
                locus.active_sidebar = s_idx;
                locus.focus_region = FocusRegion::Sidebar;
                locus.sidebar[s_idx].focus_panel(panel_id);
            }
        }
        self.touch_active_locus_mru();
        self.pause_hidden_files_media();
        if let Some(crate::apps::PanelState::MailThread { thread_id, .. }) =
            self.panels.get(&panel_id).map(|p| &p.state)
        {
            let tid = thread_id.clone();
            self.request_thread_load_if_needed(&tid);
            self.ensure_thread_images_requested(&tid);
        } else if matches!(
            self.panels.get(&panel_id).map(|p| &p.state),
            Some(crate::apps::PanelState::SqlRowInspector { .. })
        ) {
            self.request_sql_row_detail_for_panel(panel_id);
        }
        if record_nav {
            self.mark_focused_thread_read_if_mail();
            self.record_current_nav(NavEventKind::FocusedPanel);
        }
        if auto_preview_files {
            self.ensure_focused_files_dir_preview();
        }
        self.reconcile_panel_approval_alerts();
    }

    pub fn focus_left(&mut self) {
        if self.is_focus_in_sidebar() {
            let stepped = self
                .current_locus_mut()
                .active_sidebar_hierarchy_mut()
                .and_then(|h| h.focus_left())
                .is_some();
            if stepped {
                self.fullscreen_panel = None;
                self.blur_all_list_filters(None);
                self.reconcile_visible_panels_hydration();
                self.mark_focused_thread_read_if_mail();
                self.record_current_nav(NavEventKind::FocusedPanel);
            } else if !self.current_locus().main.is_empty() {
                // At leftmost root of sidebar -> cross back into Main Stage.
                self.fullscreen_panel = None;
                self.blur_all_list_filters(None);
                self.current_locus_mut().focus_region = FocusRegion::Main;
                self.reconcile_visible_panels_hydration();
                self.ensure_focused_files_dir_preview();
                self.mark_focused_thread_read_if_mail();
                self.record_current_nav(NavEventKind::FocusedPanel);
            }
            return;
        }
        if self.current_locus_mut().main.focus_left().is_some() {
            self.fullscreen_panel = None;
            self.blur_all_list_filters(None);
            self.reconcile_visible_panels_hydration();
            self.ensure_focused_files_dir_preview();
            self.mark_focused_thread_read_if_mail();
            self.record_current_nav(NavEventKind::FocusedPanel);
        }
    }

    pub fn focus_right(&mut self) {
        if self.is_focus_in_sidebar() {
            if self
                .current_locus_mut()
                .active_sidebar_hierarchy_mut()
                .and_then(|h| h.focus_right())
                .is_some()
            {
                self.fullscreen_panel = None;
                self.blur_all_list_filters(None);
                self.reconcile_visible_panels_hydration();
                self.mark_focused_thread_read_if_mail();
                self.record_current_nav(NavEventKind::FocusedPanel);
            }
            return;
        }

        let was_preview = self.main_hierarchy().preview_active;
        if self.current_locus_mut().main.focus_right().is_some() {
            self.fullscreen_panel = None;
            self.blur_all_list_filters(None);
            self.reconcile_visible_panels_hydration();
            self.ensure_focused_files_dir_preview();
            self.mark_focused_thread_read_if_mail();
            self.record_current_nav(if was_preview {
                NavEventKind::PromotedPreview
            } else {
                NavEventKind::FocusedPanel
            });
        } else if self.current_locus().sidebar_open && !self.current_locus().sidebar.is_empty() {
            // Past rightmost panel of Main -> enter Sidebar.
            self.fullscreen_panel = None;
            self.blur_all_list_filters(None);
            self.current_locus_mut().focus_region = FocusRegion::Sidebar;
            self.reconcile_visible_panels_hydration();
            self.mark_focused_thread_read_if_mail();
            self.record_current_nav(NavEventKind::FocusedPanel);
        }
    }

    pub fn promote_preview(&mut self) -> bool {
        if self.is_focus_in_sidebar() {
            return false;
        }
        if self.current_locus_mut().main.promote_preview().is_some() {
            self.fullscreen_panel = None;
            self.blur_all_list_filters(None);
            self.reconcile_visible_panels_hydration();
            self.ensure_focused_files_dir_preview();
            self.mark_focused_thread_read_if_mail();
            self.record_current_nav(NavEventKind::PromotedPreview);
            return true;
        }
        false
    }

    /// Opens a child panel from `parent_id`.
    /// - If `parent_id` lives in **Main**, opens beside it (either Preview or Focused).
    /// - If `parent_id` lives in **Sidebar**, opens RIGHT INSIDE THE SAME SIDEBAR
    ///   (moving focus immediately into the child since Sidebar shows 1 panel at a time).
    pub fn open_child_from(&mut self, parent_id: PanelId, target: NavTarget, as_preview: bool) {
        let Some((l_idx, side, parent_p_idx)) = self.locate_panel(parent_id) else {
            return;
        };
        let in_sidebar = side.is_some();
        // Sidebar displays 1 panel at a time -> opening a child inside Sidebar always navigates in-place.
        let effective_preview = if in_sidebar { false } else { as_preview };

        // Avoid respawning if identical child is already immediately linked.
        let existing_match = self
            .hierarchy_at(l_idx, side)
            .and_then(|h| h.child_of(parent_id))
            .and_then(|(cid, is_prev)| {
                let inst = self.panels.get(&cid)?;
                (inst.key.kind == target.kind && inst.key.arg == target.arg)
                    .then_some((cid, is_prev))
            });

        if let Some((cid, is_prev)) = existing_match {
            if target.kind == "mail.thread" {
                let preview_hidden = effective_preview && self.is_fullscreen();
                if !preview_hidden {
                    self.request_thread_load_if_needed(&target.arg);
                }
                if effective_preview {
                    if !preview_hidden {
                        self.ensure_thread_images_requested(&target.arg);
                    }
                } else {
                    self.ensure_thread_images_requested_on_open(&target.arg);
                }
            } else if target.kind == "sql.row" {
                self.request_sql_row_detail_for_panel(cid);
            }
            if !effective_preview {
                // Option A: explicitly opening a child panel exits Fullscreen back to side-by-side view.
                self.fullscreen_panel = None;
                self.blur_all_list_filters(None);
                self.set_active_locus(l_idx);
                let promoted = if is_prev && side.is_none() {
                    let locus = &mut self.loci[l_idx];
                    locus.focus_region = FocusRegion::Main;
                    locus.main.promote_preview().is_some()
                } else {
                    false
                };
                if promoted {
                    self.touch_active_locus_mru();
                    self.ensure_focused_files_dir_preview();
                    self.mark_focused_thread_read_if_mail();
                    self.record_current_nav(NavEventKind::PromotedPreview);
                } else {
                    self.focus_panel(cid);
                }
            } else if !is_prev && side.is_none() {
                // Re-activate preview mode on an already-linked adjacent child and align focus.
                self.set_active_locus(l_idx);
                let locus = &mut self.loci[l_idx];
                locus.focus_region = FocusRegion::Main;
                locus.main.focused_index = parent_p_idx;
                locus.main.preview_active = true;
                self.touch_active_locus_mru();
            }
            return;
        }

        if !effective_preview {
            // Option A: explicitly opening a child panel exits Fullscreen back to side-by-side view.
            self.fullscreen_panel = None;
            self.blur_all_list_filters(None);
        }

        let thread_to_load = (target.kind == "mail.thread").then(|| target.arg.clone());
        let note_to_load = (target.kind == "notes.editor").then(|| target.arg.clone());
        let is_sql_row = target.kind == "sql.row";
        let child_id = self.spawn_panel(PanelKey::new(target.kind, target.arg));
        let replaced = match side {
            None => {
                let replaced = self.loci[l_idx]
                    .main
                    .open_child(parent_id, child_id, effective_preview);
                self.loci[l_idx].focus_region = FocusRegion::Main;
                self.set_active_locus(l_idx);
                self.touch_active_locus_mru();
                replaced
            }
            Some(s_idx) => {
                self.loci[l_idx].sidebar_open = true;
                self.loci[l_idx].active_sidebar = s_idx;
                self.loci[l_idx].focus_region = FocusRegion::Sidebar;
                self.set_active_locus(l_idx);
                self.touch_active_locus_mru();
                self.loci[l_idx].sidebar[s_idx].open_child(parent_id, child_id, false)
            }
        };

        for dead in replaced {
            let is_terminal = self
                .panels
                .get(&dead)
                .is_some_and(|p| matches!(p.state, crate::apps::PanelState::Terminal { .. }));
            if is_terminal {
                // Never silently terminate a running shell when a parent opens a new child;
                // park the displaced Terminal panel in this Locus's Sidebar instead.
                self.park_terminal_in_locus_sidebar(l_idx, dead);
            } else {
                self.cleanup_detached_panel(dead);
            }
        }

        if let Some(tid) = thread_to_load {
            let preview_hidden = effective_preview && self.is_fullscreen();
            if !preview_hidden {
                self.request_thread_load_if_needed(&tid);
            }
            if effective_preview {
                if !preview_hidden {
                    self.ensure_thread_images_requested(&tid);
                }
            } else {
                self.ensure_thread_images_requested_on_open(&tid);
            }
        }
        if is_sql_row {
            self.request_sql_row_detail_for_panel(child_id);
        }
        if let Some(nid) = note_to_load {
            self.request_note_load_if_needed(&nid);
        }

        if effective_preview {
            let locus_id = self.loci[l_idx].id;
            let main_hid = self.loci[l_idx].main.id;
            if let Some(inst) = self.panels.get(&child_id) {
                let key = inst.key.clone();
                let title = inst.title(&self.store, &self.effects);
                self.history.record(
                    NavEventKind::PreviewedPanel,
                    locus_id,
                    l_idx,
                    main_hid,
                    child_id,
                    key,
                    title,
                );
            }
        } else {
            self.mark_focused_thread_read_if_mail();
            self.record_current_nav(NavEventKind::OpenedPanel);
        }
        self.sync_files_panels();
        if !effective_preview {
            self.ensure_focused_files_dir_preview();
        }
    }

    pub fn close_panel(&mut self, panel_id: PanelId) {
        let Some((l_idx, side, _)) = self.locate_panel(panel_id) else {
            return;
        };

        self.blur_all_list_filters(None);
        let locus_id = self.loci[l_idx].id;
        match side {
            Some(s_idx) => {
                let Some((detached, survives)) =
                    self.loci[l_idx].sidebar[s_idx].close_panel(panel_id)
                else {
                    return;
                };
                for id in detached {
                    self.cleanup_detached_panel(id);
                }
                if !survives {
                    let hid = self.loci[l_idx].sidebar[s_idx].id;
                    self.loci[l_idx].remove_sidebar_hierarchy(hid);
                }
            }
            None => {
                let Some((detached, _survives)) = self.loci[l_idx].main.close_panel(panel_id)
                else {
                    return;
                };
                for id in detached {
                    self.cleanup_detached_panel(id);
                }
            }
        }
        self.cleanup_locus_after_detach(locus_id);
        self.sync_files_panels();
        self.record_current_nav(NavEventKind::ClosedPanel);
    }

    /// Tears down one detached panel (`close_panel` or `open_child_from` replacement), preserving
    /// any closed Terminal's live CWD for history reopen and refcounting `session_id` before
    /// emitting `Effect::TerminalClose`.
    fn cleanup_detached_panel(&mut self, id: PanelId) {
        if self.fullscreen_panel == Some(id) {
            self.fullscreen_panel = None;
        }
        let removed_card_path = self.cleanup_files_state_before_remove(id);
        self.flush_closing_panel_draft(id);
        self.flush_closing_panel_note(id);
        if let Some(removed) = self.panels.remove(&id)
            && let crate::apps::PanelState::Terminal {
                session_id, cwd, ..
            } = removed.state
        {
            let live_cwd = self
                .store
                .terminals
                .get(&session_id)
                .map(|m| m.cwd.clone())
                .filter(|d| !d.trim().is_empty() && d != "~")
                .or(cwd);
            if let Some(dir) = live_cwd {
                if self.closed_terminal_cwds.len() >= 64 {
                    self.closed_terminal_cwds.clear();
                }
                self.closed_terminal_cwds.insert(session_id.clone(), dir);
            }
            let still_referenced = self.panels.values().any(|p| {
                matches!(
                    &p.state,
                    crate::apps::PanelState::Terminal { session_id: s, .. } if s == &session_id
                )
            });
            if !still_referenced {
                self.store.terminals.remove(&session_id);
                self.effects.push(Effect::TerminalClose { session_id });
            }
        }
        self.store.sql_panel_pages.remove(&id.0);
        self.store.sql_panel_desired.remove(&id.0);
        if let Some(cpath) = removed_card_path {
            self.maybe_release_unreferenced_card(&cpath);
        }
    }

    /// Returns `true` if any panel strictly downstream of `parent_id` in its hierarchy is a `Terminal`.
    pub(super) fn panel_has_downstream_terminal(&self, parent_id: PanelId) -> bool {
        self.locate_panel(parent_id)
            .and_then(|(l_idx, side, p_idx)| {
                self.hierarchy_at(l_idx, side).map(|h| {
                    h.panels.get(p_idx + 1..).is_some_and(|downstream| {
                        downstream.iter().any(|desc_id| {
                            self.panels.get(desc_id).is_some_and(|p| {
                                matches!(p.state, crate::apps::PanelState::Terminal { .. })
                            })
                        })
                    })
                })
            })
            .unwrap_or(false)
    }

    fn park_terminal_in_locus_sidebar(&mut self, l_idx: usize, panel_id: PanelId) {
        if self.fullscreen_panel == Some(panel_id) {
            self.fullscreen_panel = None;
        }
        let hid = self.alloc_hierarchy_id();
        let locus = &mut self.loci[l_idx];
        let activate = locus.sidebar.is_empty();
        locus.push_sidebar_hierarchy(Hierarchy::new(hid, panel_id), activate);
        locus.sidebar_open = true;
    }

    /// Closes `panel_id` just like [`Self::close_panel`], except any downstream `Terminal`
    /// panels in the detached subtree are parked safely in this Locus's Sidebar instead of being
    /// terminated. Used by agent and custom-panel automated closes so they can never kill a user's
    /// shell indirectly.
    pub(super) fn close_panel_preserving_terminals(&mut self, panel_id: PanelId) {
        if matches!(
            self.panels.get(&panel_id).map(|p| &p.state),
            Some(crate::apps::PanelState::Terminal { .. })
        ) {
            return;
        }
        let Some((l_idx, side, _)) = self.locate_panel(panel_id) else {
            return;
        };

        self.blur_all_list_filters(None);
        let locus_id = self.loci[l_idx].id;
        let detached = match side {
            Some(s_idx) => {
                let Some((detached, survives)) =
                    self.loci[l_idx].sidebar[s_idx].close_panel(panel_id)
                else {
                    return;
                };
                if !survives {
                    let hid = self.loci[l_idx].sidebar[s_idx].id;
                    self.loci[l_idx].remove_sidebar_hierarchy(hid);
                }
                detached
            }
            None => {
                let Some((detached, _survives)) = self.loci[l_idx].main.close_panel(panel_id)
                else {
                    return;
                };
                detached
            }
        };
        for id in detached {
            if id != panel_id
                && self
                    .panels
                    .get(&id)
                    .is_some_and(|p| matches!(p.state, crate::apps::PanelState::Terminal { .. }))
            {
                self.park_terminal_in_locus_sidebar(l_idx, id);
            } else {
                self.cleanup_detached_panel(id);
            }
        }
        self.cleanup_locus_after_detach(locus_id);
        self.sync_files_panels();
        self.record_current_nav(NavEventKind::ClosedPanel);
    }

    pub fn close_focused_panel(&mut self) {
        if let Some(pid) = self.focused_panel_id() {
            self.close_panel(pid);
        }
    }
}
