//! Pure platform- and UI-agnostic domain model, semantic Universal UI Language,
//! isolated effects, and headless E2E verification harness for Superapp v2.

pub mod apps;
pub mod effects;
pub mod headless;
pub mod hierarchy;
pub mod history;
pub mod layout;
pub mod listview;
pub mod locus;
pub mod mail_model;
pub mod panel;
pub mod spring;
pub mod state;
pub mod ui;

pub use apps::{DemoStore, LaunchTemplate, PanelInstance, PanelState};
pub use effects::{Clock, Effect, EffectLog, EffectRecord, EffectStatus, FakeClock};
pub use headless::{HeadlessSession, run_builtin_headless_suite};
pub use hierarchy::{Hierarchy, HierarchyId};
pub use history::{NavEntry, NavEventKind, NavHistory};
pub use layout::{
    FoldPosture, FoldStageLayout, LayoutConfig, PanelPlacement, StageLayout,
    compute_fold_stage_layout, compute_stage_layout,
};
pub use listview::{
    AutocompleteItem, FilterTagDef, ListRow, ListState, ListViewModel, ProjectedRow, TagKind,
};
pub use locus::{FocusRegion, Locus, LocusId};
pub use mail_model::{
    DraftLifecycle, MailAccount, MailAlias, MailDraftRecord, MailFolder, MailHydration,
    MailInlinePart, MailMessageRecord, MailProviderKind, MailThreadRecord, MailtoPayload,
    QuotedKind, QuotedRichContent,
};
pub use panel::{
    ChildRef, LocalUndoStack, PanelAction, PanelContext, PanelId, PanelKey, PanelRef, PanelView,
    PanelWidth, SqlQuery,
};
pub use spring::Spring;
pub use state::{
    DropDestination, ExistingMatch, FooterSnapshot, GlobalAlert, GlobalAlertAction, LauncherItem,
    LocusSummary, LocusSwitcherState, OverlayMode, ShellState, SidebarHierarchyTab,
    SidebarViewInfo,
};
pub use ui::{
    Align, AttachmentChip, Brick, DocBlock, DocMode, FeedEntry, FormField, InlineSpan, InlineStat,
    MetaEntry, NavTarget, RichDoc, SelectOption, TextKind, TextRunBlock, Tone, UiDocument,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_headless_e2e_suite_passes_completely() {
        let report = run_builtin_headless_suite().expect("headless E2E suite failed");
        assert_eq!(report.len(), 7);
    }

    #[test]
    fn local_undo_and_navigational_history_remain_strictly_independent() {
        let mut state = ShellState::demo();
        // Switch to Notes & Spec -> Manifesto Editor focused
        state.switch_locus_index(1);
        let fid = state.focused_panel_id().unwrap();
        let before = state.panels[&fid].editor_text().unwrap().to_string();
        state.run_panel_action(fid, "note.append_thought");
        state.dispatch_local_undo();
        assert_eq!(state.panels[&fid].editor_text().unwrap(), before);

        // Save emits isolated SaveNote effect
        state.run_panel_action(fid, "note.append_thought");
        state.run_panel_action(fid, "note.save");
        assert!(state
            .effects
            .recorded()
            .iter()
            .any(|e| matches!(e, Effect::SaveNote { .. })));

        // Nav history jumps back to Locus 1 Inbox without altering note text
        state.nav_back();
        assert_eq!(state.active_locus, 0);
    }
}
