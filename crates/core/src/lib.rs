//! Pure domain model and universal UI language for Superapp v2.

pub mod apps;
pub mod hierarchy;
pub mod history;
pub mod layout;
pub mod listview;
pub mod locus;
pub mod panel;
pub mod state;
pub mod ui;

pub use apps::{DemoStore, LaunchTemplate, PanelInstance};
pub use hierarchy::{Hierarchy, HierarchyId};
pub use history::{NavEntry, NavEventKind, NavHistory};
pub use layout::{LayoutConfig, PanelPlacement, StageLayout, compute_stage_layout};
pub use listview::{
    AutocompleteItem, FilterTagDef, ListRow, ListState, ListViewModel, ProjectedRow, TagKind,
};
pub use locus::{Locus, LocusId};
pub use panel::{
    ChildRef, LocalUndoStack, PanelAction, PanelContext, PanelId, PanelKey, PanelRef, PanelView,
    PanelWidth, SqlQuery,
};
pub use state::{
    DropDestination, ExistingMatch, FooterSnapshot, GlobalRecord, LauncherItem, Notification,
    OverlayMode, ShellState,
};
pub use ui::{
    Block, CheckItem, ListItem, MetaEntry, NavTarget, ProseKind, ProseParagraph, StatItem,
    TableRow, TimelineEntry, Tone, UiDocument,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_hierarchy_enforces_single_parent_and_child_and_subtree_detach() {
        let mut state = ShellState::demo();
        // Switch to Notes & Spec locus: NotesIndex -> Manifesto -> Backlinks (preview)
        state.switch_locus_index(1);
        let h = state.active_hierarchy().unwrap().clone();
        assert_eq!(h.panels.len(), 3);
        let root = h.panels[0];
        let mid = h.panels[1];
        let leaf = h.panels[2];

        assert_eq!(h.parent_of(root), None);
        assert_eq!(h.child_of(root).unwrap().0, mid);
        assert_eq!(h.parent_of(mid), Some(root));
        assert_eq!(h.child_of(mid), Some((leaf, true)));

        // Move `mid` to current Locus sidebar -> carries `leaf` along, severs parent `root`!
        assert!(state.move_panel_to_current_sidebar(mid));
        let locus = state.current_locus();
        assert!(locus.sidebar_open);
        // Active hierarchy retains only `root`.
        assert_eq!(locus.active().unwrap().panels, vec![root]);
        // New sidebar hierarchy contains `[mid, leaf]` with no parent above `mid`.
        let moved_h = locus.hierarchies.last().unwrap();
        assert_eq!(moved_h.panels, vec![mid, leaf]);
        assert_eq!(moved_h.parent_of(mid), None);
    }

    #[test]
    fn extract_panel_to_new_locus_preserves_children_and_drops_parent() {
        let mut state = ShellState::demo();
        state.switch_locus_index(1);
        let h = state.active_hierarchy().unwrap().clone();
        let mid = h.panels[1];
        let leaf = h.panels[2];
        let initial_loci = state.loci.len();

        assert!(state.extract_panel_to_new_locus(mid));
        assert_eq!(state.loci.len(), initial_loci + 1);
        let new_h = state.active_hierarchy().unwrap();
        assert_eq!(new_h.panels, vec![mid, leaf]);
        assert_eq!(new_h.parent_of(mid), None);
    }

    #[test]
    fn launcher_can_move_existing_panel_to_sidebar_without_switching_away() {
        let mut state = ShellState::demo();
        let start_locus = state.current_locus().id;
        let start_active_h = state.active_hierarchy().unwrap().id;

        // Find existing Note Manifesto in Locus 2 from Launcher while in Locus 1.
        state.launcher_query = "Manifesto".into();
        let results = state.launcher_results();
        let item = results.iter().find(|r| r.existing.is_some()).unwrap();
        let existing_id = item.existing.as_ref().unwrap().panel_id;

        state.launcher_move_existing_to_sidebar(existing_id);

        // Stayed in Locus 1, kept active hierarchy unchanged, moved panel + child to sidebar!
        assert_eq!(state.current_locus().id, start_locus);
        assert_eq!(state.active_hierarchy().unwrap().id, start_active_h);
        assert!(state.current_locus().sidebar_open);
        assert!(state
            .current_locus()
            .hierarchies
            .iter()
            .any(|h| h.panels.first() == Some(&existing_id) && h.panels.len() == 2));
    }

    #[test]
    fn footer_exposes_both_focused_and_preview_actions() {
        let state = ShellState::demo();
        let footer = state.footer_snapshot();
        assert_eq!(footer.focused_title, "Inbox");
        assert!(!footer.focused_actions.is_empty());
        assert!(footer.preview_title.is_some());
        assert!(!footer.preview_actions.is_empty());
    }

    #[test]
    fn local_undo_is_scoped_strictly_to_focused_panel() {
        let mut state = ShellState::demo();
        // Locus 1 Inbox does not have local undo.
        state.dispatch_local_undo();
        assert!(state
            .latest_notification()
            .unwrap()
            .message
            .contains("no local undo"));

        // Locus 2 Manifesto Editor has local undo.
        state.switch_locus_index(1);
        let fid = state.focused_panel_id().unwrap();
        let before = state.panels.get(&fid).unwrap().editor_text().unwrap().to_string();
        state.run_panel_action(fid, "note.append_thought");
        let after = state.panels.get(&fid).unwrap().editor_text().unwrap().to_string();
        assert_ne!(before, after);

        state.dispatch_local_undo();
        assert_eq!(state.panels.get(&fid).unwrap().editor_text().unwrap(), before);
        state.dispatch_local_redo();
        assert_eq!(state.panels.get(&fid).unwrap().editor_text().unwrap(), after);
    }

    #[test]
    fn navigational_history_tracks_back_and_forward_independently() {
        let mut state = ShellState::demo();
        let start_panel = state.focused_panel_id().unwrap();
        state.promote_preview();
        let promoted = state.focused_panel_id().unwrap();
        assert_ne!(start_panel, promoted);

        assert!(state.history.can_back());
        state.nav_back();
        assert_eq!(state.focused_panel_id().unwrap(), start_panel);

        assert!(state.history.can_forward());
        state.nav_forward();
        assert_eq!(state.focused_panel_id().unwrap(), promoted);
    }

    #[test]
    fn panel_context_includes_identity_links_sql_and_actions() {
        let state = ShellState::demo();
        let ctx = state.focused_context().unwrap();
        assert_eq!(ctx.key, PanelKey::new("mail.inbox", "primary"));
        assert!(ctx.parent.is_none());
        assert!(ctx.child.as_ref().unwrap().is_preview);
        assert!(!ctx.sql_queries.is_empty());
        assert!(!ctx.available_actions.is_empty());
        let md = ctx.to_markdown();
        assert!(md.contains("SQL Queries"));
        assert!(md.contains("Available Actions"));
        assert!(md.contains("[in preview]"));
    }

    #[test]
    fn reusable_listview_supports_filtering_multi_select_batch_and_live_preview() {
        let mut state = ShellState::demo();
        let inbox_id = state.focused_panel_id().unwrap();

        // Mark first row with Space, then move down with Shift+Down to extend mark and live-preview row 2!
        state.trigger_space_action();
        state.move_focused_selection(1, true);
        let footer = state.footer_snapshot();
        assert!(footer
            .focused_actions
            .iter()
            .any(|a| a.label == "Archive (2)"));
        // Preview automatically switched to second thread while focus stayed in Inbox!
        assert_eq!(state.focused_panel_id(), Some(inbox_id));
        assert!(footer
            .preview_title
            .as_deref()
            .unwrap()
            .contains("GPUI"));

        // Filter to @starred -> hides row 2 (which is still marked!) in the hidden-marks band
        state.focus_list_filter(inbox_id);
        state.list_filter_type("@starred");
        let view = state.panel_view(inbox_id).unwrap();
        let vm = view
            .document
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert_eq!(vm.marked_count, 2);
        assert_eq!(vm.hidden_marked.len(), 1);

        // Batch archive affects BOTH visible and hidden marked rows!
        state.run_panel_action(inbox_id, "inbox.batch_archive");
        let archived = state.store.threads.iter().filter(|t| t.archived).count();
        assert_eq!(archived, 2);
    }
}
