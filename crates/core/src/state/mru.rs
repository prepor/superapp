//! MRU Locus tracking, `Ctrl+Tab` quick switcher, and Locus stepping.

use crate::history::NavEventKind;
use crate::locus::LocusId;

use super::{LocusSummary, LocusSwitcherState, OverlayMode, ShellState};

impl ShellState {
    /// Structured summary for a Locus by ID (used by `Ctrl+Tab` switcher cards).
    pub fn locus_summary(&self, id: LocusId) -> Option<LocusSummary> {
        let index = self.loci.iter().position(|l| l.id == id)?;
        let locus = &self.loci[index];
        let main_panel_units = locus
            .main
            .panels
            .iter()
            .enumerate()
            .map(|(i, pid)| {
                let u = self
                    .panels
                    .get(pid)
                    .map(|p| p.max_width.units())
                    .unwrap_or(5);
                (u, i == locus.main.focused_index && !locus.main.is_empty())
            })
            .collect();
        Some(LocusSummary {
            id,
            index,
            main_title: self.locus_main_title(index),
            main_panel_units,
            sidebar_count: locus.sidebar.len(),
            sidebar_open: locus.sidebar_open,
            is_active: index == self.active_locus,
        })
    }

    /// Keeps `locus_mru` synced with existing Loci, placing the currently active Locus at index 0,
    /// and prunes any removed Loci from an active `locus_switcher`.
    pub(super) fn touch_active_locus_mru(&mut self) {
        let live_ids: Vec<LocusId> = self.loci.iter().map(|l| l.id).collect();
        self.locus_mru.retain(|id| live_ids.contains(id));
        for &id in &live_ids {
            if !self.locus_mru.contains(&id) {
                self.locus_mru.push(id);
            }
        }
        if let Some(active_id) = self.loci.get(self.active_locus).map(|l| l.id) {
            self.locus_mru.retain(|&id| id != active_id);
            self.locus_mru.insert(0, active_id);
        }
        if let Some(sw) = &mut self.locus_switcher {
            sw.order.retain(|id| live_ids.contains(id));
            if sw.order.is_empty() {
                self.locus_switcher = None;
            } else {
                sw.selected = sw.selected.min(sw.order.len() - 1);
            }
        }
    }

    pub fn switch_locus_index(&mut self, index: usize) {
        self.blur_all_list_filters(None);
        if index < self.loci.len() && index != self.active_locus {
            self.fullscreen_panel = None;
            self.set_active_locus(index);
            self.touch_active_locus_mru();
            self.mark_focused_thread_read_if_mail();
            self.sync_files_panels();
            self.record_current_nav(NavEventKind::SwitchedLocus);
        } else {
            self.touch_active_locus_mru();
        }
    }

    pub fn switch_locus_by_id(&mut self, id: LocusId) {
        if let Some(idx) = self.loci.iter().position(|l| l.id == id) {
            self.switch_locus_index(idx);
        }
    }

    /// Instantly toggles to the most recently used sibling Locus (`locus_mru[1]`),
    /// matching single-tap `Ctrl+Tab` / mobile bottom-bar quick switch.
    pub fn switch_to_recent_locus(&mut self) -> bool {
        self.touch_active_locus_mru();
        if let Some(&recent_id) = self.locus_mru.get(1) {
            self.switch_locus_by_id(recent_id);
            return true;
        }
        false
    }

    /// Cycles active Locus forward or backward by 1 slot (e.g. mobile bottom-bar swipe).
    pub fn step_active_locus(&mut self, forward: bool) -> bool {
        let len = self.loci.len();
        if len <= 1 {
            return false;
        }
        let next = if forward {
            (self.active_locus + 1) % len
        } else {
            (self.active_locus + len - 1) % len
        };
        self.switch_locus_index(next);
        true
    }

    /// `Ctrl+Tab` / `Ctrl+Shift+Tab`: opens the MRU Locus switcher (highlighting the most recent
    /// Locus) or steps selection forward/backward while `Ctrl` stays held.
    /// Returns `true` if any panel's `ListView` filter was blurred (so host shells can invalidate caches).
    pub fn step_locus_switcher(&mut self, reverse: bool) -> bool {
        let blurred = self.blur_all_list_filters(None);
        self.touch_active_locus_mru();
        if let Some(sw) = &mut self.locus_switcher {
            let len = sw.order.len().max(1);
            sw.selected = if reverse {
                (sw.selected + len - 1) % len
            } else {
                (sw.selected + 1) % len
            };
        } else {
            let order = self.locus_mru.clone();
            if order.is_empty() {
                return blurred;
            }
            let selected = if order.len() <= 1 {
                0
            } else if reverse {
                order.len() - 1
            } else {
                1
            };
            self.overlay = OverlayMode::None;
            self.overview_open = false;
            self.fullscreen_panel = None;
            self.locus_switcher = Some(LocusSwitcherState { order, selected });
        }
        blurred
    }

    /// Commits the highlighted Locus when `Ctrl` is released (or clicked).
    pub fn commit_locus_switcher(&mut self) -> bool {
        let Some(sw) = self.locus_switcher.take() else {
            return false;
        };
        if let Some(&target_id) = sw.order.get(sw.selected)
            && self.loci.iter().any(|l| l.id == target_id)
        {
            self.switch_locus_by_id(target_id);
            return true;
        }
        false
    }

    /// Highlights a specific Locus inside the open `Ctrl+Tab` switcher (for hover or `1`–`9` jump).
    pub fn select_locus_switcher_id(&mut self, id: LocusId) -> bool {
        let Some(sw) = &mut self.locus_switcher else {
            return false;
        };
        if let Some(pos) = sw.order.iter().position(|&lid| lid == id)
            && sw.selected != pos
        {
            sw.selected = pos;
            return true;
        }
        false
    }

    /// Highlights the Locus at 0-based `locus_idx` (`1`–`9`) inside the open `Ctrl+Tab` switcher.
    pub fn select_locus_switcher_by_locus_index(&mut self, locus_idx: usize) -> bool {
        let Some(lid) = self.loci.get(locus_idx).map(|l| l.id) else {
            return false;
        };
        self.select_locus_switcher_id(lid)
    }

    /// Commits a specific Locus clicked directly inside the `Ctrl+Tab` switcher HUD.
    pub fn commit_locus_switcher_id(&mut self, id: LocusId) -> bool {
        if self.locus_switcher.take().is_none() {
            return false;
        }
        if self.loci.iter().any(|l| l.id == id) {
            self.switch_locus_by_id(id);
            return true;
        }
        false
    }

    /// Cancels `Ctrl+Tab` switching (`Esc`) without changing the active Locus.
    pub fn cancel_locus_switcher(&mut self) -> bool {
        self.locus_switcher.take().is_some()
    }
}
