//! Dedicated navigational history (completely independent of panel-local undo).
//!
//! Records opening, closing, focusing, previewing, switching hierarchies, and
//! switching Loci so users can move Back / Forward across their workspace trail.

use crate::hierarchy::HierarchyId;
use crate::locus::LocusId;
use crate::panel::{PanelId, PanelKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum NavEventKind {
    Boot,
    OpenedPanel,
    PreviewedPanel,
    PromotedPreview,
    ClosedPanel,
    FocusedPanel,
    SwitchedHierarchy,
    SwitchedLocus,
    ExtractedToLocus,
    MovedToSidebar,
}

impl NavEventKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Boot => "Start",
            Self::OpenedPanel => "Opened",
            Self::PreviewedPanel => "Previewed",
            Self::PromotedPreview => "Entered preview",
            Self::ClosedPanel => "Closed",
            Self::FocusedPanel => "Focused",
            Self::SwitchedHierarchy => "Switched chain",
            Self::SwitchedLocus => "Switched locus",
            Self::ExtractedToLocus => "Extracted locus",
            Self::MovedToSidebar => "Moved to sidebar",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NavEntry {
    pub seq: u64,
    pub kind: NavEventKind,
    pub locus_id: LocusId,
    pub locus_index: usize,
    pub hierarchy_id: HierarchyId,
    pub panel_id: PanelId,
    pub panel_key: PanelKey,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct NavHistory {
    entries: Vec<NavEntry>,
    cursor: usize,
    next_seq: u64,
    capacity: usize,
}

impl Default for NavHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl NavHistory {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            cursor: 0,
            next_seq: 1,
            capacity: 120,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        kind: NavEventKind,
        locus_id: LocusId,
        locus_index: usize,
        hierarchy_id: HierarchyId,
        panel_id: PanelId,
        panel_key: PanelKey,
        title: impl Into<String>,
    ) {
        let title = title.into();

        // Deduplicate consecutive identical location hops when simply re-clicking focus.
        if let Some(cur) = self.current()
            && cur.locus_id == locus_id
            && cur.hierarchy_id == hierarchy_id
            && cur.panel_id == panel_id
            && kind == NavEventKind::FocusedPanel
        {
            return;
        }

        if !self.entries.is_empty() && self.cursor + 1 < self.entries.len() {
            self.entries.truncate(self.cursor + 1);
        }

        let seq = self.next_seq;
        self.next_seq += 1;

        self.entries.push(NavEntry {
            seq,
            kind,
            locus_id,
            locus_index,
            hierarchy_id,
            panel_id,
            panel_key,
            title,
        });

        if self.entries.len() > self.capacity {
            let overflow = self.entries.len() - self.capacity;
            self.entries.drain(0..overflow);
        }

        self.cursor = self.entries.len() - 1;
    }

    pub fn current(&self) -> Option<&NavEntry> {
        self.entries.get(self.cursor)
    }

    pub fn entries(&self) -> &[NavEntry] {
        &self.entries
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn can_back(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_forward(&self) -> bool {
        !self.entries.is_empty() && self.cursor + 1 < self.entries.len()
    }

    pub fn back(&mut self) -> Option<NavEntry> {
        if self.can_back() {
            self.cursor -= 1;
            self.entries.get(self.cursor).cloned()
        } else {
            None
        }
    }

    pub fn forward(&mut self) -> Option<NavEntry> {
        if self.can_forward() {
            self.cursor += 1;
            self.entries.get(self.cursor).cloned()
        } else {
            None
        }
    }

    pub fn jump_to(&mut self, index: usize) -> Option<NavEntry> {
        if index < self.entries.len() {
            self.cursor = index;
            self.entries.get(self.cursor).cloned()
        } else {
            None
        }
    }
}
