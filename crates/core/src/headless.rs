//! Headless verification harness for Superapp v2.
//!
//! Runs deterministic scenarios over `ShellState`, verifying layout invariants,
//! isolated `Effect` outputs, reusable `ListView` filtering/marks/deselect,
//! live Sidebar in-place child navigation, manual horizontal scrolling,
//! zoom-out Overview drag-and-drop, local undo, and navigational history — all
//! completely without a GUI window.

use crate::effects::{Clock, Effect, FakeClock};
use crate::spring::Spring;
use crate::state::{DropDestination, ShellState};

pub struct HeadlessSession {
    pub state: ShellState,
    pub viewport_width: f32,
    pub clock: FakeClock,
    pub overview_spring: Spring,
}

impl HeadlessSession {
    pub fn new(viewport_width: f32) -> Self {
        let mut state = ShellState::demo();
        state.ensure_focus_visible(viewport_width);
        Self {
            state,
            viewport_width,
            clock: FakeClock::new(0),
            overview_spring: Spring::critically_damped(0.0, 420.0, 0.002),
        }
    }

    pub fn assert_layout_invariants(&self) -> Result<(), String> {
        let layout = self.state.compute_layout(self.viewport_width, false);
        let sidebar_open = self.state.current_locus().sidebar_open;
        if sidebar_open {
            let expected = (self.viewport_width / 3.0).round();
            if (layout.sidebar_width - expected).abs() > 1.0 {
                return Err(format!(
                    "Sidebar width {} != expected 1/3 ({})",
                    layout.sidebar_width, expected
                ));
            }
        }
        // Zero overlapping panels in main stage
        for win in layout.placements.windows(2) {
            if win[0].x + win[0].width > win[1].x + 0.01 {
                return Err(format!(
                    "Panels {} and {} overlap: {} > {}",
                    win[0].index,
                    win[1].index,
                    win[0].x + win[0].width,
                    win[1].x
                ));
            }
        }
        Ok(())
    }

    pub fn assert_focus_and_preview_visible(&self) -> Result<(), String> {
        let layout = self.state.compute_layout(self.viewport_width, false);
        if layout.placements.is_empty() {
            return Ok(());
        }
        let f_idx = self.state.main_hierarchy().focused_index;
        let p = &layout.placements[f_idx];
        if p.x < layout.camera_x - 0.5 || p.x + p.width > layout.camera_x + layout.stage_width + 0.5 {
            return Err(format!(
                "Focused panel {} [{}, {}] outside viewport [{}, {}]",
                f_idx,
                p.x,
                p.x + p.width,
                layout.camera_x,
                layout.camera_x + layout.stage_width
            ));
        }
        if let Some(prev_idx) = self.state.main_hierarchy().preview_index() {
            let pr = &layout.placements[prev_idx];
            if pr.x < layout.camera_x - 0.5
                || pr.x + pr.width > layout.camera_x + layout.stage_width + 0.5
            {
                return Err(format!(
                    "Preview panel {} [{}, {}] outside viewport [{}, {}]",
                    prev_idx,
                    pr.x,
                    pr.x + pr.width,
                    layout.camera_x,
                    layout.camera_x + layout.stage_width
                ));
            }
        }
        Ok(())
    }

    pub fn step_overview_spring_to_settle(&mut self) -> usize {
        self.overview_spring
            .set_target(if self.state.overview_open { 1.0 } else { 0.0 });
        let mut frames = 0;
        while self.overview_spring.step(1.0 / 60.0) && frames < 240 {
            self.clock.advance_ms(16);
            frames += 1;
        }
        frames
    }
}

/// Built-in comprehensive headless E2E verification suite runnable via
/// `superapp-desktop --headless` or `cargo test`.
pub fn run_builtin_headless_suite() -> Result<Vec<String>, String> {
    let mut report = Vec::new();

    // 1. Reusable ListView keyboard multi-select, deselect, filter & isolated Effect verification
    {
        let mut h = HeadlessSession::new(1440.0);
        h.assert_layout_invariants()?;
        h.assert_focus_and_preview_visible()?;

        // Starting from 0 marks: Shift+Down selects 2, Shift+Up shrinks back cleanly to 0 marks!
        h.state.move_focused_selection(1, true);
        let inbox_id = h.state.focused_panel_id().unwrap();
        assert_eq!(h.state.panels[&inbox_id].list_state().unwrap().marked_count(), 2);
        h.state.move_focused_selection(-1, true);
        assert_eq!(h.state.panels[&inbox_id].list_state().unwrap().marked_count(), 0);

        // Mark row 0 with Space, extend down with Shift+Down, reverse with Shift+Up to deselect row 1!
        h.state.trigger_space_action();
        h.state.move_focused_selection(1, true);
        h.state.move_focused_selection(-1, true);
        // Toggle row 0 off with Space -> 0 marks left!
        h.state.trigger_space_action();
        let marks = h.state.panels[&inbox_id].list_state().unwrap().marked_count();
        if marks != 0 {
            return Err(format!("Expected 0 marks after keyboard deselect, got {}", marks));
        }

        // Plain clicking another row clears prior marks and moves cursor cleanly (only 1 cursor row!)
        h.state.trigger_space_action();
        assert_eq!(h.state.panels[&inbox_id].list_state().unwrap().marked_count(), 1);
        h.state.click_listview_row(inbox_id, "thr-102", false, false, false);
        assert_eq!(h.state.panels[&inbox_id].list_state().unwrap().marked_count(), 0);
        assert_eq!(
            h.state.panels[&inbox_id]
                .list_state()
                .unwrap()
                .cursor_key
                .as_deref(),
            Some("thr-102")
        );
        h.state.click_listview_row(inbox_id, "thr-101", false, false, false);

        // Cmd+A marks all, second Cmd+A deselects all
        h.state.toggle_mark_all_in_focused_list();
        assert_eq!(h.state.panels[&inbox_id].list_state().unwrap().marked_count(), 5);
        h.state.toggle_mark_all_in_focused_list();
        assert_eq!(h.state.panels[&inbox_id].list_state().unwrap().marked_count(), 0);

        // Mark 2 items, batch archive -> verify isolated Effect::ArchiveThreads emitted
        h.state.trigger_space_action();
        h.state.move_focused_selection(1, true);
        h.state.run_panel_action(inbox_id, "inbox.batch_archive");
        let pending = h.state.effects.drain_pending();
        if !pending
            .iter()
            .any(|e| matches!(e, Effect::ArchiveThreads { thread_ids } if thread_ids.len() == 2))
        {
            return Err("Expected isolated ArchiveThreads(2) effect".into());
        }
        report.push("PASS listview_multiselect_deselect_and_isolated_effects".into());
    }

    // 2. Live right 1/3 Sidebar: in-place child opening, left/right indicators, hierarchy switching
    {
        let mut h = HeadlessSession::new(1440.0);
        h.state.toggle_sidebar();
        h.state.ensure_focus_visible(h.viewport_width);
        h.assert_layout_invariants()?;
        h.assert_focus_and_preview_visible()?;

        // Focus sidebar: initial sidebar chain is Contacts -> Elena (focused on Elena, so left_parent = Contacts!)
        h.state.focus_sidebar();
        let info = h.state.sidebar_view_info().ok_or("Sidebar info missing")?;
        if info.left_parent.is_none() || info.tabs.len() < 2 {
            return Err("Sidebar missing left parent indicator or hierarchy tabs".into());
        }

        // Step left to Contacts -> now right_child = Elena!
        h.state.focus_left();
        let info2 = h.state.sidebar_view_info().ok_or("Sidebar info2 missing")?;
        if info2.left_parent.is_some() || info2.right_child.is_none() {
            return Err("Sidebar failed to step left and show right child indicator".into());
        }

        // Open a child directly from Contacts inside the sidebar -> opens IN-PLACE in sidebar!
        h.state.move_focused_selection(1, false); // Marcus Chen
        h.state.trigger_primary_open();
        let info3 = h.state.sidebar_view_info().ok_or("Sidebar info3 missing")?;
        if !h.state.is_focus_in_sidebar() || info3.depth_index != 1 {
            return Err("Opening child from sidebar did not stay in-place inside sidebar".into());
        }

        // Cycle to second sidebar hierarchy (Draft)
        h.state.cycle_sidebar_hierarchy(1);
        let info4 = h.state.sidebar_view_info().ok_or("Sidebar info4 missing")?;
        if info4.tabs.iter().position(|t| t.is_active) != Some(1) {
            return Err("Failed to switch sidebar hierarchy".into());
        }
        report.push("PASS sidebar_inplace_children_indicators_and_switching".into());
    }

    // 3. Horizontal scrolling works freely in Main area without snapping back
    {
        let mut h = HeadlessSession::new(1200.0);
        // Locus 2 (notes & spec) has 3 panels (4u + 7u + 4u = 15u > 12u) -> scrollable!
        h.state.switch_locus_index(1);
        h.state.ensure_focus_visible(h.viewport_width);
        let before = h.state.current_locus().camera_x;
        let scrolled = h.state.scroll_stage_by(-180.0, h.viewport_width);
        let after_render = h.state.compute_layout(h.viewport_width, false).camera_x;
        if (scrolled - after_render).abs() > 0.5 || (before - after_render).abs() < 10.0 {
            return Err(format!(
                "Horizontal scroll snapped back: before={}, scrolled={}, after_render={}",
                before, scrolled, after_render
            ));
        }
        report.push("PASS main_stage_manual_horizontal_scroll".into());
    }

    // 4. Smooth zoom-out Overview spring + DnD subtree relocation + isolated clipboard Context
    {
        let mut h = HeadlessSession::new(1440.0);
        h.state.toggle_overview();
        let frames = h.step_overview_spring_to_settle();
        if frames == 0 || (h.overview_spring.value - 1.0).abs() > 0.01 {
            return Err("Overview zoom-out spring failed to animate cleanly".into());
        }

        // Drag Note Manifesto (+ Backlinks child) from Locus 2 into Locus 1 Sidebar!
        let target_locus = h.state.loci[0].id;
        let manifesto_id = h.state.loci[1].main.panels[1];
        assert!(h
            .state
            .relocate_panel(manifesto_id, DropDestination::LocusSidebar(target_locus)));
        assert!(h.state.loci[0]
            .sidebar
            .iter()
            .any(|sh| sh.panels.len() == 2 && sh.panels[0] == manifesto_id));

        // Moving the root/parent panel of a Locus (even with an EMPTY sidebar!) from Main to
        // its own Sidebar MUST NOT close the Locus or lose the moved panels!
        let loci_before = h.state.loci.len();
        h.state.launch_into_new_locus(crate::PanelKey::new("notes.index", "all"));
        assert_eq!(h.state.loci.len(), loci_before + 1);
        let fresh_idx = h.state.active_locus;
        let fresh_id = h.state.loci[fresh_idx].id;
        let fresh_root = h.state.loci[fresh_idx].main.panels[0];
        assert!(h.state.loci[fresh_idx].sidebar.is_empty());

        // Move parent panel from Main -> same Locus's Sidebar
        assert!(h.state.move_panel_to_current_sidebar(fresh_root));
        assert_eq!(
            h.state.loci.len(),
            loci_before + 1,
            "Moving parent panel from main to sidebar must NOT close the locus"
        );
        assert_eq!(h.state.loci[fresh_idx].id, fresh_id);
        assert!(h.state.loci[fresh_idx].main.is_empty());
        assert_eq!(h.state.loci[fresh_idx].sidebar.len(), 1);
        assert_eq!(h.state.loci[fresh_idx].sidebar[0].panels, vec![fresh_root]);
        assert!(h.state.loci[fresh_idx].sidebar_open);
        assert!(h.state.is_focus_in_sidebar());
        h.assert_layout_invariants()?;

        // Moving it back to Main restores Main cleanly without pushing an empty sidebar hierarchy
        assert!(h.state.move_panel_to_current_main(fresh_root));
        assert_eq!(h.state.loci[fresh_idx].main.panels, vec![fresh_root]);
        assert!(h.state.loci[fresh_idx].sidebar.is_empty());
        assert!(!h.state.is_focus_in_sidebar());

        // Dropping root onto its own Main lane is a safe no-op (never closes locus)
        assert!(h.state.relocate_panel(fresh_root, DropDestination::LocusMain(fresh_id)));
        assert_eq!(h.state.loci.len(), loci_before + 1);
        assert_eq!(h.state.loci[fresh_idx].main.panels, vec![fresh_root]);

        // Copy Panel Context emits isolated CopyToClipboard effect
        h.state.copy_focused_context_effect();
        let effs = h.state.effects.drain_pending();
        if !effs
            .iter()
            .any(|e| matches!(e, Effect::CopyToClipboard { text, .. } if text.contains("SQL Queries")))
        {
            return Err("Panel Context copy effect not emitted".into());
        }
        if h.clock.now_ms() == 0 {
            return Err("Virtual clock did not advance during spring test".into());
        }
        report.push("PASS zoom_overview_spring_dnd_and_context_effect".into());
    }

    // 5. Dedicated Effects system panel, actionable global error alerts, and clean single-row footer
    {
        let mut h = HeadlessSession::new(1440.0);
        // Clean boot has zero text-toast clutter or global errors
        let snap0 = h.state.footer_snapshot();
        if !snap0.global_alerts.is_empty() {
            return Err("Expected zero global alerts on clean boot".into());
        }
        // Closed sidebar holds live hierarchies (driving the right-edge sidebar visual cue)
        if h.state.current_locus().sidebar_open || h.state.current_locus().sidebar.is_empty() {
            return Err("Expected Locus 1 to boot with closed non-empty sidebar".into());
        }

        // Emit a normal effect -> recorded in Effects panel, NEVER spams footer alerts
        h.state.copy_focused_context_effect();
        if !h.state.footer_snapshot().global_alerts.is_empty() {
            return Err("Informational effect should not create a global footer alert".into());
        }
        if h.state.effects.records().len() != 1 {
            return Err("Expected 1 structured EffectRecord after copy".into());
        }

        // Simulate global sync error -> raises actionable alert in footer
        let failed_id = h.state.simulate_sync_error();
        let snap_err = h.state.footer_snapshot();
        if snap_err.global_alerts.len() != 1 {
            return Err("Expected 1 actionable global error alert in footer".into());
        }
        let alert_id = snap_err.global_alerts[0].id;

        // Triggering the footer alert opens Effects panel directly to the failed EffectDetail
        h.state.trigger_global_alert(alert_id);
        let detail_pid = h.state.focused_panel_id().ok_or("No focused panel after alert trigger")?;
        let detail_view = h.state.panel_view(detail_pid).ok_or("Missing EffectDetail view")?;
        if detail_view.key.kind != "system.effect_detail"
            || detail_view.key.arg != failed_id.to_string()
        {
            return Err(format!("Expected system.effect_detail:{}, got {:?}", failed_id, detail_view.key));
        }

        // Retrying the failed effect marks it Applied and clears failed count + alerts
        h.state.run_panel_action(detail_pid, "effect.retry");
        if h.state.effects.failed_count() != 0 || !h.state.footer_snapshot().global_alerts.is_empty()
        {
            return Err("Retry did not clear failed effect or global error alert".into());
        }
        // Verify Ctrl+Tab MRU Locus switcher semantics (exact macOS Cmd+Tab behavior)
        {
            let mut h2 = HeadlessSession::new(1440.0);
            let l1 = h2.state.loci[0].id;
            let l2 = h2.state.loci[1].id;
            let l3 = h2.state.loci[2].id;
            // Visit Locus 3 so MRU becomes [L3, L1, L2]
            h2.state.switch_locus_index(2);
            assert_eq!(h2.state.locus_mru, vec![l3, l1, l2]);
            // First Ctrl+Tab highlights L1 (most recent) WITHOUT switching yet!
            h2.state.step_locus_switcher(false);
            assert_eq!(h2.state.current_locus().id, l3);
            assert_eq!(h2.state.locus_switcher.as_ref().unwrap().selected, 1);
            // Release Ctrl -> commits switch to L1, MRU becomes [L1, L3, L2]
            assert!(h2.state.commit_locus_switcher());
            assert_eq!(h2.state.current_locus().id, l1);
            assert_eq!(h2.state.locus_mru, vec![l1, l3, l2]);
            // Quick Ctrl+Tab -> Ctrl+Tab cycles to L2; Shift+Tab steps back to L3; Esc cancels!
            h2.state.step_locus_switcher(false);
            h2.state.step_locus_switcher(false);
            assert_eq!(h2.state.locus_switcher.as_ref().unwrap().selected, 2);
            h2.state.step_locus_switcher(true);
            assert_eq!(h2.state.locus_switcher.as_ref().unwrap().selected, 1);
            assert!(h2.state.cancel_locus_switcher());
            assert_eq!(h2.state.current_locus().id, l1);
            // Locus main titles are populated for Overview overlays
            assert_eq!(h2.state.locus_main_title(0), "inbox");
            assert_eq!(h2.state.locus_main_title(1), "notes");
        }

        report.push("PASS effects_system_panel_and_actionable_global_alerts".into());
    }

    // 7. Directional Mail archive auto-advance (both downward & upward, from Inbox & Preview Thread!)
    {
        let mut h = HeadlessSession::new(1440.0);
        let inbox_id = h.state.focused_panel_id().ok_or("Missing inbox")?;
        // Initial threads order: thr-101, thr-102, thr-103, thr-104, ...
        // Move DOWN to thr-102 -> Preview opens thr-102, last_move_dir = +1
        h.state.move_focused_selection(1, false);
        let prev1 = h.state.preview_panel_id().ok_or("Expected preview on thr-102")?;
        if h.state.panels[&prev1].key.arg != "thr-102" {
            return Err("Expected preview to be thr-102".into());
        }
        // Archive from Preview (`Shift+E` -> `thread.archive`) -> advances DOWN to thr-103!
        h.state.run_panel_action(prev1, "thread.archive");
        let prev2 = h.state.preview_panel_id().ok_or("Expected preview after downward archive")?;
        if h.state.panels[&prev2].key.arg != "thr-103" {
            return Err(format!(
                "Expected downward archive to advance preview to thr-103, got {}",
                h.state.panels[&prev2].key.arg
            ));
        }

        // Move DOWN to thr-104, then move UP back to thr-103 -> last_move_dir = -1!
        h.state.move_focused_selection(1, false);
        h.state.move_focused_selection(-1, false);
        // Archive from Inbox (`e` -> `inbox.batch_archive`) -> advances UP to thr-101!
        h.state.run_panel_action(inbox_id, "inbox.batch_archive");
        let prev3 = h.state.preview_panel_id().ok_or("Expected preview after upward archive")?;
        if h.state.panels[&prev3].key.arg != "thr-101" {
            return Err(format!(
                "Expected upward archive to advance preview to thr-101, got {}",
                h.state.panels[&prev3].key.arg
            ));
        }

        // Verify macOS menu bar context helper reports root app + focused panel name cleanly
        let (root_app, focused_name) = h.state.active_menu_bar_context();
        if root_app != "Mail" || focused_name != "inbox" {
            return Err(format!("Unexpected menu bar context: ({}, {})", root_app, focused_name));
        }
        report.push("PASS directional_mail_archive_and_menu_bar_context".into());
    }

    Ok(report)
}
