//! Public shell UI snapshots, overlays, launcher matches, and DnD destinations.

use crate::apps::LaunchTemplate;
use crate::hierarchy::HierarchyId;
use crate::locus::LocusId;
use crate::panel::{PanelAction, PanelId};
use crate::ui::{NavTarget, Tone};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OverlayMode {
    None,
    Launcher,
    History,
    ContextInspector,
    Help,
}

/// Action attached to a global error or actionable global notification in the footer bar.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GlobalAlertAction {
    OpenEffects { focus_effect_id: Option<u64> },
    OpenPanel(NavTarget),
    CancelPendingSend { draft_id: String },
    RestoreTrashedNotes { note_ids: Vec<String> },
    UndoRssUnsubscribe { feed_ids: Vec<String> },
    UndoRssOpmlImport { feed_ids: Vec<String> },
    CancelFilesRun { run_id: u64 },
    FocusPanelOrOpen {
        panel_id: u64,
        call_id: String,
        target: NavTarget,
    },
}

/// Global error or actionable global notification shown on the right of the single footer bar.
/// Purely informational outcomes (sent email, saved note, copied text, etc.) NEVER create alerts—
/// they live permanently in the dedicated Effects system panel (`system.effects`).
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GlobalAlert {
    pub id: u64,
    pub message: String,
    pub tone: Tone,
    pub action_label: String,
    pub action: GlobalAlertAction,
    pub related_effect_id: Option<u64>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FooterSnapshot {
    pub focused_actions: Vec<PanelAction>,
    pub has_preview: bool,
    pub preview_actions: Vec<PanelAction>,
    pub global_alerts: Vec<GlobalAlert>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SidebarHierarchyTab {
    pub id: HierarchyId,
    pub index: usize,
    pub label: String,
    pub depth: usize,
    pub is_active: bool,
}

/// Complete state needed to render the live right 1/3 Sidebar:
/// the active panel itself, left/right parent-child indicators, and hierarchy switcher.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SidebarViewInfo {
    pub active_panel: PanelId,
    pub active_hierarchy_id: HierarchyId,
    pub is_focused: bool,
    pub left_parent: Option<(PanelId, String)>,
    pub right_child: Option<(PanelId, String)>,
    pub depth_index: usize,
    pub depth_len: usize,
    pub tabs: Vec<SidebarHierarchyTab>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExistingMatch {
    pub panel_id: PanelId,
    pub locus_id: LocusId,
    pub locus_index: usize,
    pub hierarchy_id: HierarchyId,
    pub in_sidebar: bool,
    pub descendant_count: usize,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LauncherItem {
    pub template: LaunchTemplate,
    pub existing: Option<ExistingMatch>,
}

/// Target for zoom-out Overview drag-and-drop and structural panel moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DropDestination {
    /// Move panel (+ children, losing parent) into this Locus's right 1/3 Sidebar.
    LocusSidebar(LocusId),
    /// Move panel (+ children, losing parent) to become this Locus's Main hierarchy
    /// (shelving the prior Main hierarchy into its Sidebar).
    LocusMain(LocusId),
    /// Extract panel (+ children, losing parent) into a brand-new Locus.
    NewLocus,
}

/// Active macOS Cmd+Tab-style `Ctrl+Tab` MRU Locus switcher state.
/// Held open while `Ctrl` remains pressed; commits on `Ctrl` release or click.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LocusSwitcherState {
    pub order: Vec<LocusId>,
    pub selected: usize,
}

/// Summary card data for rendering a Locus inside the `Ctrl+Tab` switcher or Overview title overlay.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LocusSummary {
    pub id: LocusId,
    pub index: usize,
    pub main_title: String,
    pub main_panel_units: Vec<(u8, bool)>,
    pub sidebar_count: usize,
    pub sidebar_open: bool,
    pub is_active: bool,
}

/// Where a panel lives: `(locus_idx, sidebar_idx_or_none_for_main, panel_idx)`.
pub type PanelLocation = (usize, Option<usize>, usize);
