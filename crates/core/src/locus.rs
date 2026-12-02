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

    /// Returns the currently focused hierarchy (either Main or active Sidebar hierarchy).
    pub fn focused_hierarchy(&self) -> &Hierarchy {
        let use_sidebar = self.sidebar_open
            && !self.sidebar.is_empty()
            && (self.focus_region == FocusRegion::Sidebar || self.main.is_empty());
        if use_sidebar {
            self.active_sidebar_hierarchy().unwrap_or(&self.main)
        } else {
            &self.main
        }
    }

    pub fn focused_hierarchy_mut(&mut self) -> &mut Hierarchy {
        let use_sidebar = self.sidebar_open
            && !self.sidebar.is_empty()
            && (self.focus_region == FocusRegion::Sidebar || self.main.is_empty());
        if use_sidebar {
            self.focus_region = FocusRegion::Sidebar;
            &mut self.sidebar[self.active_sidebar]
        } else {
            self.focus_region = FocusRegion::Main;
            &mut self.main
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
        if self.sidebar.len() <= 1 {
            return false;
        }
        let len = self.sidebar.len() as isize;
        let next = (self.active_sidebar as isize + delta).rem_euclid(len) as usize;
        self.active_sidebar = next;
        true
    }

    pub fn remove_sidebar_hierarchy(&mut self, id: HierarchyId) -> Option<Hierarchy> {
        let idx = self.sidebar.iter().position(|h| h.id == id)?;
        let removed = self.sidebar.remove(idx);
        if self.sidebar.is_empty() {
            self.active_sidebar = 0;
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
