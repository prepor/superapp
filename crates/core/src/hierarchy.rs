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

    pub fn root(&self) -> Option<PanelId> {
        self.panels.first().copied()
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

    /// Focuses `panel` inside this hierarchy. Focusing a different panel (including a
    /// previewed child) promotes/switches focus and exits preview mode; refocusing the
    /// already-focused panel preserves an active preview when a right child still exists.
    pub fn focus_panel(&mut self, panel: PanelId) -> bool {
        let Some(idx) = self.index_of(panel) else {
            return false;
        };
        if idx != self.focused_index {
            self.focused_index = idx;
            self.preview_active = false;
        } else if self.focused_index + 1 >= self.panels.len() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_child_from_middle_replaces_entire_downstream_subtree() {
        let mut h = Hierarchy::new(HierarchyId(1), PanelId(1));
        assert!(h.open_child(PanelId(1), PanelId(2), false).is_empty());
        assert!(h.open_child(PanelId(2), PanelId(3), false).is_empty());
        assert_eq!(h.panels, vec![PanelId(1), PanelId(2), PanelId(3)]);

        let replaced = h.open_child(PanelId(1), PanelId(4), true);
        assert_eq!(replaced, vec![PanelId(2), PanelId(3)]);
        assert_eq!(h.panels, vec![PanelId(1), PanelId(4)]);
        assert_eq!(h.focused_panel(), Some(PanelId(1)));
        assert_eq!(h.preview_panel(), Some(PanelId(4)));
    }

    #[test]
    fn refocusing_focused_panel_preserves_active_preview() {
        let mut h = Hierarchy::new(HierarchyId(1), PanelId(1));
        h.open_child(PanelId(1), PanelId(2), true);
        assert!(h.preview_active);
        assert_eq!(h.preview_panel(), Some(PanelId(2)));

        // Refocusing the already-focused parent preserves Preview mode.
        assert!(h.focus_panel(PanelId(1)));
        assert!(h.preview_active);
        assert_eq!(h.preview_panel(), Some(PanelId(2)));

        // Focusing the preview child promotes it and clears preview_active.
        assert!(h.focus_panel(PanelId(2)));
        assert!(!h.preview_active);
        assert_eq!(h.focused_panel(), Some(PanelId(2)));
        assert_eq!(h.preview_panel(), None);
    }

    #[test]
    fn detach_subtree_handles_root_middle_and_empty_root_safely() {
        let mut h = Hierarchy::new(HierarchyId(1), PanelId(1));
        h.open_child(PanelId(1), PanelId(2), false);
        h.open_child(PanelId(2), PanelId(3), true);

        let (detached_mid, still_non_empty) = h.detach_subtree(PanelId(2)).unwrap();
        assert_eq!(detached_mid, vec![PanelId(2), PanelId(3)]);
        assert!(still_non_empty);
        assert_eq!(h.panels, vec![PanelId(1)]);
        assert_eq!(h.focused_index, 0);
        assert!(!h.preview_active);

        let (detached_root, non_empty) = h.detach_subtree(PanelId(1)).unwrap();
        assert_eq!(detached_root, vec![PanelId(1)]);
        assert!(!non_empty);
        assert!(h.is_empty());
        assert_eq!(h.root(), None);
        assert_eq!(h.focused_panel(), None);
    }
}
