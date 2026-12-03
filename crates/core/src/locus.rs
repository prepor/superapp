//! Locus: structured workspace with a single linear Main hierarchy (horizontally
//! scrollable) and an optional right 1/3 Sidebar holding its own list of linear
//! hierarchies (strictly one active at a time, navigating children in-place).

use crate::hierarchy::{Hierarchy, HierarchyId};
use crate::panel::PanelId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LocusId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FocusRegion {
    Main,
    Sidebar,
}

#[derive(Clone, Debug)]
pub struct Locus {
    pub id: LocusId,
    /// Single linear parent -> child hierarchy on the horizontally scrollable Main Stage.
    pub main: Hierarchy,
    /// List of linear hierarchies housed inside the optional right 1/3 Sidebar.
    pub sidebar: Vec<Hierarchy>,
    /// Index into `sidebar` for the single active sidebar hierarchy.
    pub active_sidebar: usize,
    /// Whether the right 1/3 Sidebar is currently open.
    pub sidebar_open: bool,
    /// Which side of the Locus currently holds keyboard focus.
    pub focus_region: FocusRegion,
    /// Current horizontal scroll offset of the Main Stage.
    pub camera_x: f32,
}

impl Locus {
    pub fn new(id: LocusId, main: Hierarchy) -> Self {
        Self {
            id,
            main,
            sidebar: Vec::new(),
            active_sidebar: 0,
            sidebar_open: false,
            focus_region: FocusRegion::Main,
            camera_x: 0.0,
        }
    }

    pub fn active_sidebar_hierarchy(&self) -> Option<&Hierarchy> {
        self.sidebar.get(self.active_sidebar)
    }

    pub fn active_sidebar_hierarchy_mut(&mut self) -> Option<&mut Hierarchy> {
        self.sidebar.get_mut(self.active_sidebar)
    }

    pub fn is_completely_empty(&self) -> bool {
        self.main.is_empty() && self.sidebar.is_empty()
    }

    /// Single source of truth for whether keyboard focus currently resolves to the Sidebar.
    pub fn is_focus_in_sidebar(&self) -> bool {
        self.sidebar_open
            && !self.sidebar.is_empty()
            && (self.focus_region == FocusRegion::Sidebar || self.main.is_empty())
    }

    /// Returns the currently focused hierarchy (either Main or active Sidebar hierarchy).
    pub fn focused_hierarchy(&self) -> &Hierarchy {
        if self.is_focus_in_sidebar() {
            self.active_sidebar_hierarchy().unwrap_or(&self.main)
        } else {
            &self.main
        }
    }

    pub fn focused_hierarchy_mut(&mut self) -> &mut Hierarchy {
        if self.is_focus_in_sidebar() {
            if self.active_sidebar >= self.sidebar.len() {
                self.active_sidebar = self.sidebar.len().saturating_sub(1);
            }
            self.focus_region = FocusRegion::Sidebar;
            &mut self.sidebar[self.active_sidebar]
        } else {
            self.focus_region = FocusRegion::Main;
            &mut self.main
        }
    }

    /// Replaces the Main hierarchy, shelving any non-empty previous Main chain into
    /// the Sidebar with `preview_active` cleared and resetting `camera_x`.
    pub fn replace_main(&mut self, next: Hierarchy) {
        let mut old_main = std::mem::replace(&mut self.main, next);
        self.camera_x = 0.0;
        if !old_main.is_empty() {
            old_main.preview_active = false;
            self.push_sidebar_hierarchy(old_main, false);
        }
    }

    pub fn push_sidebar_hierarchy(&mut self, hierarchy: Hierarchy, make_active: bool) {
        self.sidebar.push(hierarchy);
        if make_active || self.sidebar.len() == 1 {
            self.active_sidebar = self.sidebar.len() - 1;
        }
    }

    pub fn activate_sidebar_index(&mut self, idx: usize) -> bool {
        if idx < self.sidebar.len() {
            self.active_sidebar = idx;
            true
        } else {
            false
        }
    }

    pub fn activate_sidebar_id(&mut self, id: HierarchyId) -> bool {
        if let Some(idx) = self.sidebar.iter().position(|h| h.id == id) {
            self.active_sidebar = idx;
            true
        } else {
            false
        }
    }

    pub fn cycle_sidebar_hierarchy(&mut self, delta: isize) -> bool {
        let len = self.sidebar.len();
        if len <= 1 {
            return false;
        }
        let cur = self.active_sidebar.min(len - 1);
        let step = delta.rem_euclid(len as isize) as usize;
        self.active_sidebar = (cur + step) % len;
        true
    }

    pub fn remove_sidebar_hierarchy(&mut self, id: HierarchyId) -> Option<Hierarchy> {
        let idx = self.sidebar.iter().position(|h| h.id == id)?;
        let removed = self.sidebar.remove(idx);
        if self.sidebar.is_empty() {
            self.active_sidebar = 0;
            self.sidebar_open = false;
            self.focus_region = FocusRegion::Main;
        } else if self.active_sidebar >= self.sidebar.len() {
            self.active_sidebar = self.sidebar.len() - 1;
        } else if idx < self.active_sidebar {
            self.active_sidebar -= 1;
        }
        Some(removed)
    }

    /// Locates `panel` in either Main (`None`) or a specific Sidebar hierarchy (`Some(idx)`).
    pub fn find_panel(&self, panel: PanelId) -> Option<(Option<usize>, usize)> {
        if let Some(p_idx) = self.main.index_of(panel) {
            return Some((None, p_idx));
        }
        for (s_idx, h) in self.sidebar.iter().enumerate() {
            if let Some(p_idx) = h.index_of(panel) {
                return Some((Some(s_idx), p_idx));
            }
        }
        None
    }

    pub fn all_hierarchies(&self) -> impl Iterator<Item = (bool, &Hierarchy)> {
        std::iter::once((true, &self.main)).chain(self.sidebar.iter().map(|h| (false, h)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_sidebar_hierarchy_updates_index_and_closes_when_empty() {
        let mut locus = Locus::new(LocusId(1), Hierarchy::new(HierarchyId(1), PanelId(1)));
        locus.push_sidebar_hierarchy(Hierarchy::new(HierarchyId(2), PanelId(2)), true);
        locus.push_sidebar_hierarchy(Hierarchy::new(HierarchyId(3), PanelId(3)), true);
        locus.sidebar_open = true;
        locus.focus_region = FocusRegion::Sidebar;
        assert_eq!(locus.active_sidebar, 1);

        // Removing earlier hierarchy shifts active_sidebar down so active item stays HierarchyId(3).
        assert!(locus.remove_sidebar_hierarchy(HierarchyId(2)).is_some());
        assert_eq!(locus.active_sidebar, 0);
        assert_eq!(locus.active_sidebar_hierarchy().map(|h| h.id), Some(HierarchyId(3)));
        assert!(locus.sidebar_open);

        // Removing last hierarchy auto-closes sidebar and returns focus to Main.
        assert!(locus.remove_sidebar_hierarchy(HierarchyId(3)).is_some());
        assert!(locus.sidebar.is_empty());
        assert!(!locus.sidebar_open);
        assert_eq!(locus.focus_region, FocusRegion::Main);
        assert!(!locus.is_focus_in_sidebar());
    }

    #[test]
    fn cycle_sidebar_hierarchy_handles_extremes_and_wraps() {
        let mut locus = Locus::new(LocusId(1), Hierarchy::new(HierarchyId(1), PanelId(1)));
        assert!(!locus.cycle_sidebar_hierarchy(1));
        locus.push_sidebar_hierarchy(Hierarchy::new(HierarchyId(2), PanelId(2)), true);
        assert!(!locus.cycle_sidebar_hierarchy(1));
        locus.push_sidebar_hierarchy(Hierarchy::new(HierarchyId(3), PanelId(3)), false);
        locus.push_sidebar_hierarchy(Hierarchy::new(HierarchyId(4), PanelId(4)), false);
        assert_eq!(locus.active_sidebar, 0);

        assert!(locus.cycle_sidebar_hierarchy(-1));
        assert_eq!(locus.active_sidebar, 2);
        assert!(locus.cycle_sidebar_hierarchy(isize::MAX));
        assert!(locus.active_sidebar < 3);
        assert!(locus.cycle_sidebar_hierarchy(isize::MIN));
        assert!(locus.active_sidebar < 3);
    }

    #[test]
    fn focused_hierarchy_mut_clamps_out_of_bounds_active_sidebar() {
        let mut locus = Locus::new(LocusId(1), Hierarchy::new(HierarchyId(1), PanelId(1)));
        locus.push_sidebar_hierarchy(Hierarchy::new(HierarchyId(2), PanelId(2)), true);
        locus.sidebar_open = true;
        locus.focus_region = FocusRegion::Sidebar;
        locus.active_sidebar = 99;
        assert_eq!(locus.focused_hierarchy_mut().id, HierarchyId(2));
        assert_eq!(locus.active_sidebar, 0);
    }

    #[test]
    fn replace_main_clears_preview_and_camera() {
        let mut main = Hierarchy::new(HierarchyId(1), PanelId(1));
        main.open_child(PanelId(1), PanelId(2), true);
        let mut locus = Locus::new(LocusId(1), main);
        locus.camera_x = 240.0;

        locus.replace_main(Hierarchy::new(HierarchyId(2), PanelId(3)));
        assert_eq!(locus.camera_x, 0.0);
        assert_eq!(locus.main.panels, vec![PanelId(3)]);
        assert_eq!(locus.sidebar.len(), 1);
        assert!(!locus.sidebar[0].preview_active);
    }
}
