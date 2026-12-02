//! Locus: structured workspace holding a list of linear hierarchies with
//! strictly one active hierarchy at any time and an optional right-side Sidebar.

use crate::hierarchy::{Hierarchy, HierarchyId};
use crate::panel::PanelId;
use crate::ui::Tone;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LocusId(pub u64);

#[derive(Clone, Debug)]
pub struct Locus {
    pub id: LocusId,
    pub name: String,
    pub accent: Tone,
    /// All hierarchies belonging to this Locus (rendered in the Sidebar).
    pub hierarchies: Vec<Hierarchy>,
    /// Index into `hierarchies` for the single active hierarchy.
    pub active_hierarchy: usize,
    /// Whether the right-side 1/3 Sidebar is currently open.
    pub sidebar_open: bool,
    /// Current horizontal scroll offset of the main stage.
    pub camera_x: f32,
}

impl Locus {
    pub fn new(id: LocusId, name: impl Into<String>, accent: Tone, root_hierarchy: Hierarchy) -> Self {
        Self {
            id,
            name: name.into(),
            accent,
            hierarchies: vec![root_hierarchy],
            active_hierarchy: 0,
            sidebar_open: false,
            camera_x: 0.0,
        }
    }

    pub fn active(&self) -> Option<&Hierarchy> {
        self.hierarchies.get(self.active_hierarchy)
    }

    pub fn active_mut(&mut self) -> Option<&mut Hierarchy> {
        self.hierarchies.get_mut(self.active_hierarchy)
    }

    pub fn active_hierarchy_id(&self) -> Option<HierarchyId> {
        self.active().map(|h| h.id)
    }

    pub fn activate_hierarchy(&mut self, id: HierarchyId) -> bool {
        if let Some(idx) = self.hierarchies.iter().position(|h| h.id == id) {
            self.active_hierarchy = idx;
            self.camera_x = 0.0;
            true
        } else {
            false
        }
    }

    pub fn push_sidebar_hierarchy(&mut self, hierarchy: Hierarchy, make_active: bool) {
        self.hierarchies.push(hierarchy);
        if make_active {
            self.active_hierarchy = self.hierarchies.len() - 1;
            self.camera_x = 0.0;
        }
    }

    pub fn find_panel(&self, panel: PanelId) -> Option<(usize, usize)> {
        for (h_idx, h) in self.hierarchies.iter().enumerate() {
            if let Some(p_idx) = h.index_of(panel) {
                return Some((h_idx, p_idx));
            }
        }
        None
    }

    pub fn remove_hierarchy(&mut self, id: HierarchyId) -> Option<Hierarchy> {
        let idx = self.hierarchies.iter().position(|h| h.id == id)?;
        let removed = self.hierarchies.remove(idx);
        if self.hierarchies.is_empty() {
            self.active_hierarchy = 0;
        } else if self.active_hierarchy >= self.hierarchies.len() {
            self.active_hierarchy = self.hierarchies.len() - 1;
        } else if idx < self.active_hierarchy {
            self.active_hierarchy -= 1;
        }
        Some(removed)
    }
}
