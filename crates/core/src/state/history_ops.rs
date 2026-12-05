//! Navigational History recording and non-reentrant Back/Forward/Jump restoration.

use crate::hierarchy::Hierarchy;
use crate::history::{NavEntry, NavEventKind};
use crate::locus::FocusRegion;

use super::{OverlayMode, ShellState};

impl ShellState {
    pub(crate) fn record_current_nav(&mut self, kind: NavEventKind) {
        self.reconcile_panel_approval_alerts();
        let locus_idx = self.safe_active_locus_idx();
        let Some(locus) = self.loci.get(locus_idx) else {
            return;
        };
        let locus_id = locus.id;
        let h = locus.focused_hierarchy();
        let hid = h.id;
        let Some(pid) = h.focused_panel() else {
            return;
        };
        let Some(inst) = self.panels.get(&pid) else {
            return;
        };
        let key = inst.key.clone();
        if key.kind == "system.history" {
            return;
        }
        let title = inst.title(&self.store, &self.effects);
        self.history
            .record(kind, locus_id, locus_idx, hid, pid, key, title);
    }

    pub fn nav_back(&mut self) {
        if let Some(entry) = self.history.back() {
            self.restore_nav_entry(entry);
        }
    }

    pub fn nav_forward(&mut self) {
        if let Some(entry) = self.history.forward() {
            self.restore_nav_entry(entry);
        }
    }

    pub fn nav_jump_to(&mut self, index: usize) {
        if let Some(entry) = self.history.jump_to(index) {
            self.overlay = OverlayMode::None;
            self.restore_nav_entry(entry);
        }
    }

    /// Restores a navigational history entry WITHOUT recording a new history entry
    /// (preserving forward history cleanly even after panels have moved between chains/Loci).
    fn restore_nav_entry(&mut self, entry: NavEntry) {
        self.blur_all_list_filters(None);
        self.fullscreen_panel = None;

        // 1. Live panel still attached: restore directly (preserving Preview mode if applicable).
        if let Some((l_idx, side, p_idx)) = self.locate_panel(entry.panel_id) {
            if entry.kind == NavEventKind::PreviewedPanel && side.is_none() && p_idx > 0 {
                self.set_active_locus(l_idx);
                let locus = &mut self.loci[l_idx];
                locus.focus_region = FocusRegion::Main;
                locus.main.focused_index = p_idx - 1;
                locus.main.preview_active = true;
                self.touch_active_locus_mru();
            } else {
                self.focus_panel_internal(entry.panel_id, false, true);
            }
            return;
        }

        // 2. Closed panel, but an equivalent open panel exists by PanelKey: reuse it and update entry.
        if let Some(existing) = self.find_existing_by_key(&entry.panel_key) {
            self.focus_panel_internal(existing.panel_id, false, true);
            self.history.update_current_location(
                existing.locus_id,
                existing.locus_index,
                existing.hierarchy_id,
                existing.panel_id,
            );
            return;
        }

        // 3. Reopen once into the original Locus's Sidebar (or current Locus) and bind entry's PanelId
        //    so stepping Back/Forward over this slot never respawns duplicate panels.
        if let Some(l_idx) = self.loci.iter().position(|l| l.id == entry.locus_id) {
            self.set_active_locus(l_idx);
        }
        let note_to_load = (entry.panel_key.kind == "notes.editor").then(|| entry.panel_key.arg.clone());
        let reopen_key = if entry.panel_key.kind == "terminal.session" {
            let (parsed_id, key_cwd) =
                crate::apps::terminal::parse_terminal_arg(&entry.panel_key.arg);
            let target_cwd = self
                .closed_terminal_cwds
                .get(&parsed_id)
                .cloned()
                .or(key_cwd);
            let arg = match target_cwd {
                Some(dir) => format!(
                    "new:{}",
                    crate::apps::terminal::percent_encode_cwd(&dir)
                ),
                None => "new".into(),
            };
            crate::panel::PanelKey::new("terminal.session", arg)
        } else {
            entry.panel_key
        };
        let pid = self.spawn_panel(reopen_key);
        let hid = self.alloc_hierarchy_id();
        let locus = self.current_locus_mut();
        locus.push_sidebar_hierarchy(Hierarchy::new(hid, pid), true);
        locus.sidebar_open = true;
        locus.focus_region = FocusRegion::Sidebar;
        let active_idx = self.active_locus;
        let active_id = self.current_locus().id;
        self.touch_active_locus_mru();
        self.history
            .update_current_location(active_id, active_idx, hid, pid);
        if let Some(nid) = note_to_load {
            self.request_note_load_if_needed(&nid);
        }
    }
}
