//! Headless verification harness for Superapp v2.
//!
//! Runs deterministic scenarios over `ShellState`, verifying layout invariants,
//! isolated `Effect` outputs, reusable `ListView` filtering/marks/deselect,
//! live Sidebar in-place child navigation, manual horizontal scrolling,
//! zoom-out Overview drag-and-drop, local undo, and navigational history — all
//! completely without a GUI window and without panicking on assertion failures.

use std::collections::HashSet;

use crate::effects::{Clock, Effect, FakeClock};
use crate::locus::LocusId;
use crate::panel::PanelKey;
use crate::spring::Spring;
use crate::state::{DropDestination, ShellState};

macro_rules! check {
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err(format!($($arg)+));
        }
    };
}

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

    /// Checks structural shell invariants: zero leaked/orphaned panels, zero duplicate
    /// panel IDs across chains, non-empty Loci, and exact `locus_mru` consistency.
    pub fn assert_shell_invariants(&self) -> Result<(), String> {
        check!(!self.state.loci.is_empty(), "ShellState has zero Loci");
        check!(
            self.state.active_locus < self.state.loci.len(),
            "active_locus {} out of bounds (len={})",
            self.state.active_locus,
            self.state.loci.len()
        );
        check!(
            self.state.locus_mru.len() == self.state.loci.len(),
            "locus_mru len {} != loci len {}",
            self.state.locus_mru.len(),
            self.state.loci.len()
        );
        let active_id = self.state.current_locus().id;
        check!(
            self.state.locus_mru.first().copied() == Some(active_id),
            "locus_mru[0] {:?} != active locus {:?}",
            self.state.locus_mru.first(),
            active_id
        );

        let mut attached = HashSet::new();
        for locus in &self.state.loci {
            check!(
                !locus.is_completely_empty(),
                "Locus {:?} is completely empty",
                locus.id
            );
            for (_, h) in locus.all_hierarchies() {
                for &pid in &h.panels {
                    check!(
                        self.state.panels.contains_key(&pid),
                        "Dangling panel {:?} in hierarchy {:?}",
                        pid,
                        h.id
                    );
                    check!(
                        attached.insert(pid),
                        "Duplicate panel {:?} attached in multiple hierarchies",
                        pid
                    );
                }
            }
        }
        check!(
            attached.len() == self.state.panels.len(),
            "Leaked panels detected: {} in HashMap vs {} attached",
            self.state.panels.len(),
            attached.len()
        );
        Ok(())
    }

    pub fn assert_layout_invariants(&self) -> Result<(), String> {
        self.assert_shell_invariants()?;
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
        let p = layout
            .placements
            .get(f_idx)
            .ok_or_else(|| format!("Focused index {} out of bounds", f_idx))?;
        if p.x < layout.camera_x - 0.5 || p.x + p.width > layout.camera_x + layout.stage_width + 0.5
        {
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
            let pr = layout
                .placements
                .get(prev_idx)
                .ok_or_else(|| format!("Preview index {} out of bounds", prev_idx))?;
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

        let inbox_id = h.state.focused_panel_id().ok_or("Missing focused inbox")?;
        let marks_of = |s: &ShellState| -> Result<usize, String> {
            Ok(s.panels
                .get(&inbox_id)
                .and_then(|p| p.list_state())
                .ok_or("Missing inbox list state")?
                .marked_count())
        };

        h.state.move_focused_selection(1, true);
        check!(marks_of(&h.state)? == 2, "Expected 2 marks after Shift+Down");
        h.state.move_focused_selection(-1, true);
        check!(marks_of(&h.state)? == 0, "Expected 0 marks after Shift+Up to anchor");

        h.state.trigger_space_action();
        h.state.move_focused_selection(1, true);
        h.state.move_focused_selection(-1, true);
        h.state.trigger_space_action();
        check!(
            marks_of(&h.state)? == 0,
            "Expected 0 marks after keyboard deselect"
        );

        h.state.trigger_space_action();
        check!(marks_of(&h.state)? == 1, "Expected 1 mark after Space");
        h.state
            .click_listview_row(inbox_id, "thr-102", false, false, false);
        check!(marks_of(&h.state)? == 0, "Plain click must clear marks");
        let cur_key = h
            .state
            .panels
            .get(&inbox_id)
            .and_then(|p| p.list_state())
            .and_then(|ls| ls.cursor_key.as_deref());
        check!(cur_key == Some("thr-102"), "Expected cursor on thr-102");
        h.state
            .click_listview_row(inbox_id, "thr-101", false, false, false);

        h.state.toggle_mark_all_in_focused_list();
        check!(marks_of(&h.state)? == 5, "Expected 5 marks after Cmd+A");
        h.state.toggle_mark_all_in_focused_list();
        check!(marks_of(&h.state)? == 0, "Expected 0 marks after second Cmd+A");

        h.state.trigger_space_action();
        h.state.move_focused_selection(1, true);
        h.state.run_panel_action(inbox_id, "inbox.batch_archive");
        let pending = h.state.effects.drain_pending();
        check!(
            pending
                .iter()
                .any(|e| matches!(e, Effect::ArchiveThreads { thread_ids } if thread_ids.len() == 2)),
            "Expected isolated ArchiveThreads(2) effect"
        );
        h.assert_shell_invariants()?;
        report.push("PASS listview_multiselect_deselect_and_isolated_effects".into());
    }

    // 2. Live right 1/3 Sidebar: in-place child opening, left/right indicators, hierarchy switching
    {
        let mut h = HeadlessSession::new(1440.0);
        h.state.toggle_sidebar();
        h.state.ensure_focus_visible(h.viewport_width);
        h.assert_layout_invariants()?;
        h.assert_focus_and_preview_visible()?;

        h.state.focus_sidebar();
        let info = h.state.sidebar_view_info().ok_or("Sidebar info missing")?;
        check!(
            info.left_parent.is_some() && info.tabs.len() >= 2,
            "Sidebar missing left parent indicator or hierarchy tabs"
        );

        h.state.focus_left();
        let info2 = h.state.sidebar_view_info().ok_or("Sidebar info2 missing")?;
        check!(
            info2.left_parent.is_none() && info2.right_child.is_some(),
            "Sidebar failed to step left and show right child indicator"
        );

        h.state.move_focused_selection(1, false);
        h.state.trigger_primary_open();
        let info3 = h.state.sidebar_view_info().ok_or("Sidebar info3 missing")?;
        check!(
            h.state.is_focus_in_sidebar() && info3.depth_index == 1,
            "Opening child from sidebar did not stay in-place inside sidebar"
        );

        h.state.cycle_sidebar_hierarchy(1);
        let info4 = h.state.sidebar_view_info().ok_or("Sidebar info4 missing")?;
        check!(
            info4.tabs.iter().position(|t| t.is_active) == Some(1),
            "Failed to switch sidebar hierarchy"
        );
        h.assert_shell_invariants()?;
        report.push("PASS sidebar_inplace_children_indicators_and_switching".into());
    }

    // 3. Horizontal scrolling works freely in Main area without snapping back
    {
        let mut h = HeadlessSession::new(1200.0);
        h.state.switch_locus_index(1);
        h.state.ensure_focus_visible(h.viewport_width);
        let before = h.state.current_locus().camera_x;
        let scrolled = h.state.scroll_stage_by(-180.0, h.viewport_width);
        let after_render = h.state.compute_layout(h.viewport_width, false).camera_x;
        check!(
            (scrolled - after_render).abs() <= 0.5 && (before - after_render).abs() >= 10.0,
            "Horizontal scroll snapped back: before={}, scrolled={}, after_render={}",
            before,
            scrolled,
            after_render
        );
        h.assert_shell_invariants()?;
        report.push("PASS main_stage_manual_horizontal_scroll".into());
    }

    // 4. Smooth zoom-out Overview spring + DnD subtree relocation + invalid-drop safety + Context
    {
        let mut h = HeadlessSession::new(1440.0);
        h.state.toggle_overview();
        let frames = h.step_overview_spring_to_settle();
        check!(
            frames > 0 && (h.overview_spring.value - 1.0).abs() <= 0.01,
            "Overview zoom-out spring failed to animate cleanly"
        );

        let target_locus = h.state.loci[0].id;
        let query_id = *h
            .state
            .loci
            .get(1)
            .and_then(|l| l.main.panels.get(1))
            .ok_or("Missing SQL query panel")?;
        check!(
            h.state
                .relocate_panel(query_id, DropDestination::LocusSidebar(target_locus)),
            "Failed to relocate SQL query into Locus 1 Sidebar"
        );
        check!(
            h.state.loci[0]
                .sidebar
                .iter()
                .any(|sh| sh.panels.len() == 2 && sh.panels[0] == query_id),
            "Relocated subtree did not carry SQL row child"
        );

        // Invalid destination must fail cleanly with zero panel leaks
        check!(
            !h.state
                .relocate_panel(query_id, DropDestination::LocusSidebar(LocusId(99_999))),
            "Invalid locus relocation should return false"
        );
        h.assert_shell_invariants()?;

        // Moving root panel of a Locus with an empty Sidebar from Main -> Sidebar keeps Locus open
        let loci_before = h.state.loci.len();
        h.state
            .launch_into_new_locus(PanelKey::new("sql.tables", "local"));
        check!(
            h.state.loci.len() == loci_before + 1,
            "Expected new Locus count {}",
            loci_before + 1
        );
        let fresh_idx = h.state.active_locus;
        let fresh_id = h.state.loci[fresh_idx].id;
        let fresh_root = h.state.loci[fresh_idx]
            .main
            .root()
            .ok_or("Fresh locus missing root")?;
        check!(
            h.state.loci[fresh_idx].sidebar.is_empty(),
            "Fresh locus should start with empty sidebar"
        );

        check!(
            h.state.move_panel_to_current_sidebar(fresh_root),
            "Failed to move fresh root to sidebar"
        );
        check!(
            h.state.loci.len() == loci_before + 1,
            "Moving parent panel from main to sidebar must NOT close locus"
        );
        check!(h.state.loci[fresh_idx].id == fresh_id, "Locus ID changed");
        check!(h.state.loci[fresh_idx].main.is_empty(), "Main should be empty");
        check!(
            h.state.loci[fresh_idx].sidebar.len() == 1
                && h.state.loci[fresh_idx].sidebar[0].panels == vec![fresh_root],
            "Sidebar should contain moved root"
        );
        check!(
            h.state.loci[fresh_idx].sidebar_open && h.state.is_focus_in_sidebar(),
            "Sidebar must auto-open and focus when Main empties"
        );
        h.assert_layout_invariants()?;

        // Moving it back to Main restores Main cleanly without pushing an empty sidebar hierarchy
        check!(
            h.state.move_panel_to_current_main(fresh_root),
            "Failed to move panel back to Main"
        );
        check!(
            h.state.loci[fresh_idx].main.panels == vec![fresh_root]
                && h.state.loci[fresh_idx].sidebar.is_empty()
                && !h.state.is_focus_in_sidebar(),
            "Moving back to Main left unexpected sidebar state"
        );

        // Dropping root onto its own Main lane is a safe no-op
        check!(
            h.state
                .relocate_panel(fresh_root, DropDestination::LocusMain(fresh_id)),
            "Identity Main drop should succeed as no-op"
        );
        check!(
            h.state.loci.len() == loci_before + 1
                && h.state.loci[fresh_idx].main.panels == vec![fresh_root],
            "Identity drop mutated Locus unexpectedly"
        );

        h.state.copy_focused_context_effect();
        let effs = h.state.effects.drain_pending();
        check!(
            effs.iter()
                .any(|e| matches!(e, Effect::CopyToClipboard { text, .. } if text.contains("SQL Queries"))),
            "Panel Context copy effect not emitted"
        );
        check!(
            h.clock.now_ms() > 0,
            "Virtual clock did not advance during spring test"
        );
        h.assert_shell_invariants()?;
        report.push("PASS zoom_overview_spring_dnd_and_context_effect".into());
    }

    // 5. Dedicated Effects system panel, actionable global error alerts, and Ctrl+Tab MRU switcher
    {
        let mut h = HeadlessSession::new(1440.0);
        check!(
            h.state.footer_snapshot().global_alerts.is_empty(),
            "Expected zero global alerts on clean boot"
        );
        check!(
            !h.state.current_locus().sidebar_open && !h.state.current_locus().sidebar.is_empty(),
            "Expected Locus 1 to boot with closed non-empty sidebar"
        );

        h.state.copy_focused_context_effect();
        check!(
            h.state.footer_snapshot().global_alerts.is_empty(),
            "Informational effect should not create a global footer alert"
        );
        check!(
            h.state.effects.records().len() == 1,
            "Expected 1 structured EffectRecord after copy"
        );

        let failed_id = h.state.simulate_sync_error();
        let snap_err = h.state.footer_snapshot();
        check!(
            snap_err.global_alerts.len() == 1,
            "Expected 1 actionable global error alert in footer"
        );
        let alert_id = snap_err.global_alerts[0].id;

        h.state.trigger_global_alert(alert_id);
        let detail_pid = h
            .state
            .focused_panel_id()
            .ok_or("No focused panel after alert trigger")?;
        let detail_view = h
            .state
            .panel_view(detail_pid)
            .ok_or("Missing EffectDetail view")?;
        check!(
            detail_view.key.kind == "system.effect_detail"
                && detail_view.key.arg == failed_id.to_string(),
            "Expected system.effect_detail:{}, got {:?}",
            failed_id,
            detail_view.key
        );

        h.state.run_panel_action(detail_pid, "effect.retry");
        check!(
            h.state.effects.failed_count() == 0
                && h.state.footer_snapshot().global_alerts.is_empty(),
            "Retry did not clear failed effect or global error alert"
        );

        {
            let mut h2 = HeadlessSession::new(1440.0);
            let l1 = h2.state.loci[0].id;
            let l2 = h2.state.loci[1].id;
            let l3 = h2.state.loci[2].id;
            h2.state.switch_locus_index(2);
            check!(
                h2.state.locus_mru == vec![l3, l1, l2],
                "Unexpected MRU after switching to L3"
            );
            h2.state.step_locus_switcher(false);
            check!(
                h2.state.current_locus().id == l3
                    && h2.state.locus_switcher.as_ref().map(|s| s.selected) == Some(1),
                "First Ctrl+Tab should highlight L1 without switching yet"
            );
            check!(
                h2.state.commit_locus_switcher()
                    && h2.state.current_locus().id == l1
                    && h2.state.locus_mru == vec![l1, l3, l2],
                "Commit switcher did not switch to L1"
            );
            h2.state.step_locus_switcher(false);
            h2.state.step_locus_switcher(false);
            check!(
                h2.state.locus_switcher.as_ref().map(|s| s.selected) == Some(2),
                "Second step should highlight L2"
            );
            h2.state.step_locus_switcher(true);
            check!(
                h2.state.locus_switcher.as_ref().map(|s| s.selected) == Some(1),
                "Reverse step should highlight L3"
            );
            check!(
                h2.state.cancel_locus_switcher() && h2.state.current_locus().id == l1,
                "Cancel switcher should keep L1 active"
            );
            check!(
                h2.state.locus_main_title(0) == "inbox" && h2.state.locus_main_title(1) == "tables",
                "Unexpected locus main titles"
            );
            h2.assert_shell_invariants()?;
        }

        h.assert_shell_invariants()?;
        report.push("PASS effects_system_panel_and_actionable_global_alerts".into());
    }

    // 6. Directional Mail archive auto-advance (both downward & upward, from Inbox & Preview Thread)
    {
        let mut h = HeadlessSession::new(1440.0);
        let inbox_id = h.state.focused_panel_id().ok_or("Missing inbox")?;
        h.state.move_focused_selection(1, false);
        let prev1 = h
            .state
            .preview_panel_id()
            .ok_or("Expected preview on thr-102")?;
        check!(
            h.state.panels.get(&prev1).map(|p| p.key.arg.as_str()) == Some("thr-102"),
            "Expected preview to be thr-102"
        );
        h.state.run_panel_action(prev1, "thread.archive");
        let prev2 = h
            .state
            .preview_panel_id()
            .ok_or("Expected preview after downward archive")?;
        check!(
            h.state.panels.get(&prev2).map(|p| p.key.arg.as_str()) == Some("thr-103"),
            "Expected downward archive to advance preview to thr-103"
        );

        h.state.move_focused_selection(1, false);
        h.state.move_focused_selection(-1, false);
        h.state.run_panel_action(inbox_id, "inbox.batch_archive");
        let prev3 = h
            .state
            .preview_panel_id()
            .ok_or("Expected preview after upward archive")?;
        check!(
            h.state.panels.get(&prev3).map(|p| p.key.arg.as_str()) == Some("thr-101"),
            "Expected upward archive to advance preview to thr-101"
        );

        let (root_app, focused_name) = h.state.active_menu_bar_context();
        check!(
            root_app == "Mail" && focused_name == "inbox",
            "Unexpected menu bar context: ({}, {})",
            root_app,
            focused_name
        );
        h.assert_shell_invariants()?;
        report.push("PASS directional_mail_archive_and_menu_bar_context".into());
    }

    // 7. Filter blur lifecycle, Preview survival across filter/marks, and NavHistory Back/Forward
    {
        let mut h = HeadlessSession::new(1440.0);
        let inbox_id = h.state.focused_panel_id().ok_or("Missing inbox")?;
        check!(h.state.preview_panel_id().is_some(), "Expected initial preview");

        // Focusing filter or toggling a mark on Inbox preserves Preview
        check!(h.state.focus_list_filter(inbox_id), "focus_list_filter failed");
        check!(
            h.state.preview_panel_id().is_some() && h.state.footer_snapshot().has_preview,
            "Preview disappeared when focusing Inbox filter"
        );
        h.state.toggle_listview_mark_key(inbox_id, "thr-101");
        check!(
            !h.state.is_focused_filter_active() && h.state.preview_panel_id().is_some(),
            "Mark toggle must blur filter and preserve Preview"
        );

        // Moving to Sidebar blurs filter cleanly
        check!(h.state.focus_list_filter(inbox_id), "focus_list_filter failed");
        h.state.set_sidebar_open(true);
        h.state.focus_sidebar();
        check!(
            !h.state
                .panels
                .get(&inbox_id)
                .is_some_and(|p| p.is_filter_focused()),
            "Main filter remained focused after switching to Sidebar"
        );

        // NavHistory Back/Forward preserves trail even after panel relocation
        h.state.switch_locus_index(1);
        let sql_pid = h.state.focused_panel_id().ok_or("Missing SQL panel")?;
        let l1_id = h.state.loci[0].id;
        check!(
            h.state
                .relocate_panel(sql_pid, DropDestination::LocusSidebar(l1_id)),
            "Relocate SQL panel failed"
        );
        h.state.switch_locus_index(2);
        let cur_before = h.state.history.cursor();
        h.state.nav_back();
        check!(
            h.state.history.can_forward() && h.state.history.cursor() + 1 == cur_before,
            "nav_back corrupted forward history after relocation"
        );
        h.state.nav_forward();
        check!(
            h.state.history.cursor() == cur_before,
            "nav_forward failed to restore cursor"
        );

        h.assert_shell_invariants()?;
        report.push("PASS filter_lifecycle_preview_survival_and_nav_history".into());
    }

    // 8. Terminal app: fresh Launcher spawning, dynamic titles, Find bar, PanelContext excerpt,
    //    close effect emission, read-only Agent boundary, and Android desktop-only gating.
    {
        let mut h = HeadlessSession::new(1440.0);
        // Launch two independent terminals using the fresh `"new"` sentinel
        h.state
            .launch_into_new_locus(PanelKey::new("terminal.session", "new"));
        let term1 = h.state.focused_panel_id().ok_or("Missing first terminal")?;
        let (_, sid1) = h
            .state
            .focused_terminal_session()
            .ok_or("Focused panel must be terminal 1")?;

        h.state
            .launch_into_sidebar(PanelKey::new("terminal.session", "new"), true);
        let term2 = h.state.focused_panel_id().ok_or("Missing second terminal")?;
        let (_, sid2) = h
            .state
            .focused_terminal_session()
            .ok_or("Focused panel must be terminal 2")?;
        check!(sid1 != sid2, "Each New Terminal must allocate a unique session_id");

        // Launcher keeps `"New Terminal"` fresh AND surfaces both live open terminals
        let results = h.state.launcher_results();
        let new_entry = results
            .iter()
            .find(|r| r.template.key.kind == "terminal.session" && r.template.key.arg == "new")
            .ok_or("Missing New Terminal in Launcher")?;
        check!(
            new_entry.existing.is_none(),
            "New Terminal must stay fresh even when terminals are already open"
        );
        let live_entries = results
            .iter()
            .filter(|r| r.template.key.kind == "terminal.session" && r.existing.is_some())
            .count();
        check!(live_entries == 2, "Launcher must surface both open terminals");

        // Demo shell + Find bar + PanelContext excerpt
        check!(
            h.state.terminal_demo_submit(term2, "echo hello v2 terminal"),
            "Demo command failed"
        );
        let ctx = h
            .state
            .build_panel_context(term2)
            .ok_or("Missing terminal context")?;
        let md = ctx.to_markdown();
        check!(
            md.contains("## Terminal Output (tail)") && md.contains("hello v2 terminal"),
            "Terminal PanelContext must embed output excerpt"
        );

        check!(h.state.terminal_open_find(term2).is_some(), "open find failed");
        check!(h.state.focused_terminal_find_focused(), "find must own focus");
        check!(h.state.terminal_close_find(term2).is_some(), "close find failed");
        check!(!h.state.focused_terminal_find_focused(), "find focus must clear");

        // Agent `panels.close` must refuse closing a user's terminal
        h.state.effects.drain_pending();
        h.state.execute_agent_core_action(
            "",
            "c-close".into(),
            "panels.close",
            &format!(r#"{{"panel_id":{}}}"#, term1.0),
        );
        let close_res = h.state.effects.drain_pending();
        check!(
            close_res.iter().any(|e| matches!(
                e,
                Effect::AgentCoreActionResult { call_id, ok: false, .. } if call_id == "c-close"
            )),
            "Agent panels.close must never terminate a user's terminal"
        );

        // Agent `terminal.list` sees both terminals
        h.state.execute_agent_core_action("", "c-list".into(), "terminal.list", "{}");
        let list_res = h.state.effects.drain_pending();
        check!(
            list_res.iter().any(|e| matches!(
                e,
                Effect::AgentCoreActionResult { call_id, ok: true, output_json, .. }
                    if call_id == "c-list" && output_json.contains(&sid1) && output_json.contains(&sid2)
            )),
            "terminal.list must report both live terminals"
        );

        // User closing terminal emits Effect::TerminalClose
        h.state.close_panel(term2);
        let pending = h.state.effects.drain_pending();
        check!(
            pending.iter().any(|e| matches!(e, Effect::TerminalClose { session_id } if session_id == &sid2)),
            "Closing a terminal panel must emit Effect::TerminalClose"
        );

        // Android desktop-only gating hides New Terminal and blocks terminal.open
        h.state.set_terminal_supported(false);
        let android_results = h.state.launcher_results();
        check!(
            !android_results
                .iter()
                .any(|r| r.template.key.kind == "terminal.session"),
            "Android Launcher must hide Terminal entries"
        );
        h.state.execute_agent_core_action("", "c-open".into(), "terminal.open", "{}");
        let open_res = h.state.effects.drain_pending();
        check!(
            open_res.iter().any(|e| matches!(
                e,
                Effect::AgentCoreActionResult { call_id, ok: false, .. } if call_id == "c-open"
            )),
            "terminal.open must fail cleanly when terminal_supported=false"
        );

        h.assert_shell_invariants()?;
        report.push("PASS terminal_lifecycle_launcher_context_and_android_boundary".into());
    }

    Ok(report)
}
