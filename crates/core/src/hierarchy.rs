//! Linear parent -> child panel hierarchy.
//!
//! Structural invariant: every panel inside a hierarchy has at most one parent
//! and at most one child. Opening a child from a panel replaces any prior child
//! and its downstream descendants.

use crate::panel::PanelId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct HierarchyId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hierarchy {
    pub id: HierarchyId,
    /// Strictly linear chain: `panels[i]` is the parent of `panels[i + 1]`.
    pub panels: Vec<PanelId>,
    /// Index of the focused panel within this hierarchy.
    pub focused_index: usize,
    /// When true and `focused_index + 1 < panels.len()`, `panels[focused_index + 1]`
    /// is shown in Preview mode while focus stays on `panels[focused_index]`.
    pub preview_active: bool,
}

impl Hierarchy {
    pub fn new(id: HierarchyId, root: PanelId) -> Self {
        Self {
            id,
            panels: vec![root],
            focused_index: 0,
            preview_active: false,
        }
    }

    pub fn from_chain(id: HierarchyId, panels: Vec<PanelId>) -> Option<Self> {
        if panels.is_empty() {
            return None;
        }
        Some(Self {
            id,
            panels,
            focused_index: 0,
            preview_active: false,
        })
    }

    pub fn root(&self) -> PanelId {
        self.panels[0]
    }

    pub fn focused_panel(&self) -> Option<PanelId> {
        self.panels.get(self.focused_index).copied()
    }

    pub fn preview_index(&self) -> Option<usize> {
        if self.preview_active && self.focused_index + 1 < self.panels.len() {
            Some(self.focused_index + 1)
        } else {
            None
        }
    }

    pub fn preview_panel(&self) -> Option<PanelId> {
        self.preview_index().and_then(|idx| self.panels.get(idx).copied())
    }

    pub fn parent_of(&self, panel: PanelId) -> Option<PanelId> {
        let idx = self.index_of(panel)?;
        idx.checked_sub(1).and_then(|p| self.panels.get(p).copied())
    }

    pub fn child_of(&self, panel: PanelId) -> Option<(PanelId, bool)> {
        let idx = self.index_of(panel)?;
        let child = self.panels.get(idx + 1).copied()?;
        let is_preview = self.preview_index() == Some(idx + 1);
        Some((child, is_preview))
    }

    pub fn index_of(&self, panel: PanelId) -> Option<usize> {
        self.panels.iter().position(|&id| id == panel)
    }

    pub fn contains(&self, panel: PanelId) -> bool {
        self.index_of(panel).is_some()
    }

    /// Opens `child` directly after `parent`, replacing any prior child and its
    /// descendants. Returns the replaced panel IDs.
    pub fn open_child(&mut self, parent: PanelId, child: PanelId, as_preview: bool) -> Vec<PanelId> {
        let Some(parent_idx) = self.index_of(parent) else {
            return Vec::new();
        };
        let replaced = if parent_idx + 1 < self.panels.len() {
            self.panels.split_off(parent_idx + 1)
        } else {
            Vec::new()
        };
        self.panels.push(child);
        if as_preview {
            self.focused_index = parent_idx;
            self.preview_active = true;
        } else {
            self.focused_index = parent_idx + 1;
            self.preview_active = false;
        }
        replaced
    }

    /// Focuses `panel` inside this hierarchy. Focusing a previewed child promotes it.
    pub fn focus_panel(&mut self, panel: PanelId) -> bool {
        let Some(idx) = self.index_of(panel) else {
            return false;
        };
        self.focused_index = idx;
        if self.preview_active && self.focused_index + 1 >= self.panels.len() {
            self.preview_active = false;
        } else if self.preview_active {
            // Moving focus explicitly clears preview mode unless re-entered.
            self.preview_active = false;
        }
        true
    }

    pub fn focus_left(&mut self) -> Option<PanelId> {
        if self.focused_index > 0 {
            self.focused_index -= 1;
            self.preview_active = false;
            self.focused_panel()
        } else {
            None
        }
    }

    pub fn focus_right(&mut self) -> Option<PanelId> {
        if self.focused_index + 1 < self.panels.len() {
            self.focused_index += 1;
            self.preview_active = false;
            self.focused_panel()
        } else {
            None
        }
    }

    /// Promotes the previewed child to focused.
    pub fn promote_preview(&mut self) -> Option<PanelId> {
        let preview_idx = self.preview_index()?;
        self.focused_index = preview_idx;
        self.preview_active = false;
        self.focused_panel()
    }

    /// Detaches `panel` together with all of its descendants, severing its link to
    /// its parent. Returns `(detached_chain, hierarchy_still_non_empty)`.
    pub fn detach_subtree(&mut self, panel: PanelId) -> Option<(Vec<PanelId>, bool)> {
        let idx = self.index_of(panel)?;
        let detached = self.panels.split_off(idx);
        if self.panels.is_empty() {
            self.focused_index = 0;
            self.preview_active = false;
            Some((detached, false))
        } else {
            if self.focused_index >= self.panels.len() {
                self.focused_index = self.panels.len() - 1;
            }
            if self.focused_index + 1 >= self.panels.len() {
                self.preview_active = false;
            }
            Some((detached, true))
        }
    }

    /// Closes the currently focused panel and all its downstream children.
    pub fn close_panel(&mut self, panel: PanelId) -> Option<(Vec<PanelId>, bool)> {
        self.detach_subtree(panel)
    }

    pub fn len(&self) -> usize {
        self.panels.len()
    }

    pub fn is_empty(&self) -> bool {
        self.panels.is_empty()
    }
}
