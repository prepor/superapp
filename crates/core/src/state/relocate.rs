//! Structural subtree relocation (Overview DnD, Sidebar/Main moves, Locus extraction)
//! and Locus survival cleanup.

use crate::hierarchy::Hierarchy;
use crate::history::NavEventKind;
use crate::locus::{FocusRegion, Locus, LocusId};
use crate::panel::{PanelId, PanelKey};

use super::{DropDestination, PanelLocation, ShellState};

impl ShellState {
    pub fn locate_panel(&self, panel_id: PanelId) -> Option<PanelLocation> {
        for (l_idx, locus) in self.loci.iter().enumerate() {
            if let Some((side, p_idx)) = locus.find_panel(panel_id) {
                return Some((l_idx, side, p_idx));
            }
        }
        None
    }

    /// Detaches `panel_id` (+ descendants) from its current hierarchy WITHOUT closing any Locus.
    /// Call `cleanup_locus_after_detach` AFTER placing the detached chain at its destination.
    fn detach_panel_subtree_raw(&mut self, panel_id: PanelId) -> Option<Vec<PanelId>> {
        let (l_idx, side, _) = self.locate_panel(panel_id)?;
        match side {
            Some(s_idx) => {
                let (chain, survives) = self.loci[l_idx].sidebar[s_idx].detach_subtree(panel_id)?;
                if !survives {
                    let hid = self.loci[l_idx].sidebar[s_idx].id;
                    self.loci[l_idx].remove_sidebar_hierarchy(hid);
                }
                Some(chain)
            }
            None => {
                let (chain, _survives) = self.loci[l_idx].main.detach_subtree(panel_id)?;
                Some(chain)
            }
        }
    }

    /// Cleans up a Locus after panels were removed from it.
    /// - NEVER closes a Locus that still has panels in either Main OR Sidebar.
    /// - If Main is empty while Sidebar still has hierarchies, keeps the Locus alive with
    ///   its Sidebar open & focused.
    /// - Only removes a Locus if BOTH Main and Sidebar are completely empty (0 panels left).
    pub(super) fn cleanup_locus_after_detach(&mut self, locus_id: LocusId) {
        let Some(l_idx) = self.loci.iter().position(|l| l.id == locus_id) else {
            return;
        };
        if self.loci[l_idx].is_completely_empty() {
            if self.loci.len() > 1 {
                let removing_active = l_idx == self.active_locus;
                if removing_active {
                    self.pause_all_files_media(None);
                }
                self.loci.remove(l_idx);
                if self.active_locus >= self.loci.len() {
                    self.active_locus = self.loci.len() - 1;
                } else if l_idx < self.active_locus {
                    self.active_locus -= 1;
                }
                self.touch_active_locus_mru();
            } else {
                let root = self.spawn_panel(PanelKey::new("mail.inbox", "primary"));
                let hid = self.alloc_hierarchy_id();
                self.loci[l_idx].main = Hierarchy::new(hid, root);
                self.loci[l_idx].focus_region = FocusRegion::Main;
                self.loci[l_idx].camera_x = 0.0;
            }
        } else if self.loci[l_idx].main.is_empty() && !self.loci[l_idx].sidebar.is_empty() {
            self.loci[l_idx].sidebar_open = true;
            self.loci[l_idx].focus_region = FocusRegion::Sidebar;
        }
    }

    fn blur_filters_after_sidebar_relocate(&mut self, prev_focused: Option<PanelId>) {
        let next_focused = self.focused_panel_id();
        if next_focused == prev_focused {
            self.blur_all_list_filters(next_focused);
        } else {
            self.blur_all_list_filters(None);
        }
    }

    pub fn relocate_panel(&mut self, panel_id: PanelId, dest: DropDestination) -> bool {
        let Some((src_l_idx, src_side, src_p_idx)) = self.locate_panel(panel_id) else {
            return false;
        };
        let src_locus_id = self.loci[src_l_idx].id;

        // Validate destination Locus BEFORE detaching anything so invalid destinations
        // can never leak PanelInstances or leave a source Locus empty.
        match dest {
            DropDestination::LocusSidebar(tid) | DropDestination::LocusMain(tid) => {
                if !self.loci.iter().any(|l| l.id == tid) {
                    return false;
                }
            }
            DropDestination::NewLocus => {}
        }

        let prev_focused = self.focused_panel_id();
        self.fullscreen_panel = None;

        // Guard no-op relocations so we never churn IDs or remove a locus on an identity drop.
        match dest {
            DropDestination::LocusMain(tid)
                if tid == src_locus_id && src_side.is_none() && src_p_idx == 0 =>
            {
                self.blur_all_list_filters(None);
                self.loci[src_l_idx].focus_region = FocusRegion::Main;
                self.set_active_locus(src_l_idx);
                self.touch_active_locus_mru();
                self.reconcile_visible_panels_hydration();
                return true;
            }
            DropDestination::LocusSidebar(tid) if tid == src_locus_id && src_p_idx == 0 => {
                if let Some(s_idx) = src_side {
                    let focused_in_this_sidebar = prev_focused
                        .is_some_and(|fp| self.loci[src_l_idx].sidebar[s_idx].contains(fp));
                    let preserve_other_sidebar = !focused_in_this_sidebar
                        && src_l_idx == self.active_locus
                        && self.loci[src_l_idx].is_focus_in_sidebar();
                    if !preserve_other_sidebar {
                        self.loci[src_l_idx].active_sidebar = s_idx;
                    }
                    self.loci[src_l_idx].sidebar_open = true;
                    if focused_in_this_sidebar || self.loci[src_l_idx].main.is_empty() {
                        self.loci[src_l_idx].focus_region = FocusRegion::Sidebar;
                    }
                    if focused_in_this_sidebar {
                        self.set_active_locus(src_l_idx);
                    }
                    self.blur_filters_after_sidebar_relocate(prev_focused);
                    self.touch_active_locus_mru();
                    self.reconcile_visible_panels_hydration();
                    return true;
                }
            }
            DropDestination::NewLocus
                if src_side.is_none()
                    && src_p_idx == 0
                    && self.loci[src_l_idx].sidebar.is_empty() =>
            {
                self.blur_all_list_filters(None);
                self.set_active_locus(src_l_idx);
                self.touch_active_locus_mru();
                self.reconcile_visible_panels_hydration();
                return true;
            }
            _ => {}
        }

        let Some(chain) = self.detach_panel_subtree_raw(panel_id) else {
            return false;
        };
        let new_h_id = self.alloc_hierarchy_id();
        let Some(mut new_hierarchy) = Hierarchy::from_chain(new_h_id, chain) else {
            return false;
        };
        let focused_pos_in_chain = prev_focused.and_then(|fp| new_hierarchy.index_of(fp));

        let nav_kind = match dest {
            DropDestination::LocusSidebar(target_locus_id) => {
                if let Some(l_idx) = self.loci.iter().position(|l| l.id == target_locus_id) {
                    let preserve_sidebar_focus = focused_pos_in_chain.is_none()
                        && l_idx == self.active_locus
                        && self.loci[l_idx].is_focus_in_sidebar();
                    if let Some(idx) = focused_pos_in_chain {
                        new_hierarchy.focused_index = idx;
                    }
                    self.loci[l_idx].push_sidebar_hierarchy(new_hierarchy, !preserve_sidebar_focus);
                    self.loci[l_idx].sidebar_open = true;
                    if focused_pos_in_chain.is_some() || self.loci[l_idx].main.is_empty() {
                        self.loci[l_idx].focus_region = FocusRegion::Sidebar;
                    }
                    if focused_pos_in_chain.is_some() {
                        self.set_active_locus(l_idx);
                    }
                    Some(NavEventKind::MovedToSidebar)
                } else {
                    None
                }
            }
            DropDestination::LocusMain(target_locus_id) => {
                if let Some(l_idx) = self.loci.iter().position(|l| l.id == target_locus_id) {
                    self.loci[l_idx].replace_main(new_hierarchy);
                    self.loci[l_idx].focus_region = FocusRegion::Main;
                    self.set_active_locus(l_idx);
                    Some(NavEventKind::SwitchedHierarchy)
                } else {
                    None
                }
            }
            DropDestination::NewLocus => {
                let lid = self.alloc_locus_id();
                let locus = Locus::new(lid, new_hierarchy);
                self.loci.push(locus);
                let new_idx = self.loci.len() - 1;
                self.set_active_locus(new_idx);
                Some(NavEventKind::ExtractedToLocus)
            }
        };

        if let Some(kind) = nav_kind {
            self.cleanup_locus_after_detach(src_locus_id);
            if matches!(dest, DropDestination::LocusSidebar(_)) {
                self.blur_filters_after_sidebar_relocate(prev_focused);
            } else {
                self.blur_all_list_filters(None);
            }
            self.touch_active_locus_mru();
            self.reconcile_visible_panels_hydration();
            if !matches!(dest, DropDestination::LocusSidebar(_)) {
                self.ensure_focused_files_dir_preview();
            }
            self.record_current_nav(kind);
            true
        } else {
            false
        }
    }

    pub fn move_panel_to_current_sidebar(&mut self, panel_id: PanelId) -> bool {
        let lid = self.current_locus().id;
        self.relocate_panel(panel_id, DropDestination::LocusSidebar(lid))
    }

    pub fn move_panel_to_current_main(&mut self, panel_id: PanelId) -> bool {
        let lid = self.current_locus().id;
        self.relocate_panel(panel_id, DropDestination::LocusMain(lid))
    }

    pub fn extract_panel_to_new_locus(&mut self, panel_id: PanelId) -> bool {
        self.relocate_panel(panel_id, DropDestination::NewLocus)
    }
}
