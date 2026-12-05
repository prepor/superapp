//! Calendar state operations on `ShellState`: hydration, FTS filtering, Time-Grid & Month-Grid
//! selection/stepping/drag-create/drag-reschedule, Find-a-Time slot scrubbing, FormField toggle,
//! and debounced local calendar draft persistence.

use std::collections::HashSet;

use crate::apps::PanelState;
use crate::apps::calendar::{
    build_time_grid_model, resolved_grid_day_count, upsert_store_draft,
};
use crate::calendar_model::{
    CalendarDraftLifecycle, CalendarHydration, CivilDate, RecurrenceScope, format_hm,
};
use crate::effects::Effect;
use crate::panel::PanelId;
use crate::ui::NavTarget;

use super::ShellState;

impl ShellState {
    /// Applies a fresh live `CalendarHydration` snapshot pushed from `CalendarEngine`,
    /// keeping open `CalendarDraft` panels synchronized with server conflict/save outcomes
    /// without clobbering actively edited dirty text.
    pub fn apply_calendar_hydration(&mut self, hydration: CalendarHydration) {
        let was_live = self.store.calendar.live_mode;
        self.store.calendar = hydration;
        self.sync_calendar_draft_panels_from_store();
        if !was_live && self.store.calendar.live_mode {
            self.ensure_calendar_ranges_for_open_panels();
        }
    }

    fn ensure_calendar_ranges_for_open_panels(&mut self) {
        let win_start = self.store.calendar.sync.window_start_date.clone();
        let win_end = self.store.calendar.sync.window_end_date.clone();
        let mut ranges: Vec<(String, String)> = Vec::new();
        for panel in self.panels.values() {
            match &panel.state {
                PanelState::CalendarGrid { anchor_date, .. } => {
                    if let Some(d) = CivilDate::parse(anchor_date) {
                        let start = d.add_days(-7).format();
                        let end = d.add_days(14).format();
                        if win_start.is_empty() || start < win_start || end > win_end {
                            ranges.push((start, end));
                        }
                    }
                }
                PanelState::CalendarMonth { year, month, .. } => {
                    let first = CivilDate {
                        year: *year,
                        month: *month,
                        day: 1,
                    };
                    let start = first.monday_of_week().format();
                    let end = first.monday_of_week().add_days(42).format();
                    if win_start.is_empty() || start < win_start || end > win_end {
                        ranges.push((start, end));
                    }
                }
                PanelState::CalendarAgenda {
                    day_scope: Some(day),
                    ..
                } => {
                    if let Some(d) = CivilDate::parse(day) {
                        let start = d.add_days(-1).format();
                        let end = d.add_days(7).format();
                        if win_start.is_empty() || start < win_start || end > win_end {
                            ranges.push((start, end));
                        }
                    }
                }
                _ => {}
            }
        }
        for (start_date, end_date) in ranges {
            self.effects.push_ephemeral(Effect::CalendarEnsureRange {
                start_date,
                end_date,
            });
        }
    }

    pub fn set_calendar_fts_matches(&mut self, hits: Option<HashSet<String>>) {
        self.store.calendar_fts_matches = hits;
    }

    /// Synchronizes open `CalendarDraft` panels from `store.calendar.drafts` whenever a background
    /// write or `Find a Time -> Use This Time` updates the persisted draft.
    pub fn sync_calendar_draft_panels_from_store(&mut self) {
        for panel in self.panels.values_mut() {
            let PanelState::CalendarDraft {
                draft,
                notes,
                dirty,
                validation_error,
                restore_state,
            } = &mut panel.state
            else {
                continue;
            };
            if *restore_state != crate::apps::DraftRestoreState::Ready {
                if let Some(latest) = self
                    .store
                    .calendar
                    .drafts
                    .iter()
                    .find(|d| d.id == draft.id)
                {
                    **draft = latest.clone();
                    *notes = crate::panel::LocalUndoStack::new(latest.form.notes.clone());
                    *dirty = false;
                    *validation_error = None;
                    *restore_state = crate::apps::DraftRestoreState::Ready;
                } else if self.store.calendar.live_mode {
                    *dirty = false;
                    *validation_error = None;
                    *restore_state = crate::apps::DraftRestoreState::Missing;
                }
                continue;
            }
            if let Some(latest) = self
                .store
                .calendar
                .drafts
                .iter()
                .find(|d| d.id == draft.id)
            {
                if latest.revision > draft.revision || (!*dirty && latest != draft.as_ref()) {
                    let prev_notes = draft.form.notes.clone();
                    **draft = latest.clone();
                    if latest.form.notes != prev_notes {
                        notes.commit(latest.form.notes.clone());
                    }
                    *dirty = false;
                } else {
                    // Always surface authoritative lifecycle / conflict / error updates.
                    draft.lifecycle = latest.lifecycle;
                    draft.last_error = latest.last_error.clone();
                    draft.last_op_id = latest.last_op_id.clone();
                    draft.can_retry_op = latest.can_retry_op;
                    draft.meet_status_label = latest.meet_status_label.clone();
                    draft.conflict_remote_etag = latest.conflict_remote_etag.clone();
                    draft.client_event_id = latest.client_event_id.clone();
                    draft.pending_zone_conversion = latest.pending_zone_conversion;
                }
            } else if draft.lifecycle == CalendarDraftLifecycle::Saving {
                // Backend commit completed and deleted the transient draft row: mark immutable Saved
                // so a repeat click/shortcut can never resurrect a duplicate event!
                draft.lifecycle = CalendarDraftLifecycle::Saved;
                draft.last_error = None;
                draft.can_retry_op = false;
                *dirty = false;
            }
        }
    }

    /// Keeps `store.calendar.now_ms` advancing on host ticks so the 5-minute Find-a-Time staleness
    /// guard enforces real wall-clock age even when no new hydration snapshot has arrived.
    pub fn update_calendar_wall_clock(&mut self, wall_now_ms: i64) {
        if self.store.calendar.live_mode && wall_now_ms > self.store.calendar.now_ms {
            self.store.calendar.now_ms = wall_now_ms;
        }
    }

    /// Toggles a `FormField::Toggle` on `panel_id`, automatically dispatching any mapped
    /// panel action (e.g. `AccountDetail` Mail/Calendar service toggles).
    pub fn toggle_panel_form_field(&mut self, panel_id: PanelId, field_id: &str) -> bool {
        if self.locate_panel(panel_id).is_none() {
            return false;
        }
        if self.focused_panel_id() != Some(panel_id) {
            self.focus_panel(panel_id);
        }
        let (changed, action_to_run) = self
            .panels
            .get_mut(&panel_id)
            .map(|p| p.toggle_form_field(field_id))
            .unwrap_or((false, None));
        if changed
            && let Some(PanelState::CalendarDraft { draft, .. }) =
                self.panels.get(&panel_id).map(|p| &p.state)
        {
            upsert_store_draft(&mut self.store, draft);
        }
        if let Some(aid) = action_to_run {
            self.run_panel_action(panel_id, aid);
        }
        changed
    }

    /// Flushes dirty `CalendarDraft` panels to local SQLite (`calendar_drafts`) via isolated effects.
    pub fn enqueue_dirty_calendar_draft_saves(&mut self) -> usize {
        if !self.store.calendar.live_mode {
            return 0;
        }
        let mut to_save = Vec::new();
        for panel in self.panels.values_mut() {
            if let PanelState::CalendarDraft {
                draft,
                notes,
                dirty,
                restore_state,
                ..
            } = &mut panel.state
                && *restore_state == crate::apps::DraftRestoreState::Ready
                && *dirty
                && !draft.is_locked()
            {
                draft.form.notes = notes.current().clone();
                draft.revision = draft.revision.saturating_add(1);
                draft.updated_at_ms = self.store.calendar.now_ms;
                *dirty = false;
                to_save.push((**draft).clone());
            }
        }
        let count = to_save.len();
        for draft in to_save {
            upsert_store_draft(&mut self.store, &draft);
            self.effects.push(Effect::CalendarSaveDraft {
                draft: Box::new(draft),
            });
        }
        count
    }

    /// Selects an event inside `calendar.grid` (opening or updating live `calendar.event` Preview,
    /// or promoting focus to it when `promote == true` or clicking an already-selected event).
    pub fn calendar_grid_select_event(
        &mut self,
        panel_id: PanelId,
        event_id: &str,
        promote: bool,
    ) -> bool {
        let Some(panel) = self.panels.get_mut(&panel_id) else {
            return false;
        };
        let already_selected = match &mut panel.state {
            PanelState::CalendarGrid {
                selected_event_id, ..
            } => {
                let same = selected_event_id.as_deref() == Some(event_id);
                *selected_event_id = Some(event_id.to_string());
                same
            }
            PanelState::CalendarMonth {
                selected_event_id, ..
            } => {
                let same = selected_event_id.as_deref() == Some(event_id);
                *selected_event_id = Some(event_id.to_string());
                same
            }
            _ => return false,
        };
        if self.focused_panel_id() != Some(panel_id) {
            self.focus_panel(panel_id);
        }
        if let Some(did) = event_id.strip_prefix("draft:") {
            let title = self
                .store
                .calendar
                .drafts
                .iter()
                .find(|d| d.id == did)
                .map(|d| {
                    if d.form.title.trim().is_empty() {
                        "New Event".to_string()
                    } else {
                        d.form.title.clone()
                    }
                })
                .unwrap_or_else(|| "New Event".into());
            self.open_child_from(
                panel_id,
                NavTarget::new("calendar.draft", format!("draft:{did}"), title),
                false,
            );
            return true;
        }
        let title = self
            .store
            .calendar
            .events
            .iter()
            .find(|e| e.id == event_id)
            .map(|e| e.title.clone())
            .unwrap_or_else(|| "Event".into());
        let target = NavTarget::new("calendar.event", event_id, title);
        let focus_child = promote || (already_selected && self.preview_panel_id().is_some());
        self.open_child_from(panel_id, target, !focus_child);
        true
    }

    /// Steps chronologically across visible events in `calendar.grid` (`j`/`k`/`↓`/`↑`) or
    /// across days in `calendar.month`, updating live `calendar.event` Preview cleanly.
    pub fn calendar_step_cursor(&mut self, panel_id: PanelId, delta: isize) -> bool {
        let Some(panel) = self.panels.get(&panel_id) else {
            return false;
        };
        match &panel.state {
            PanelState::CalendarGrid {
                anchor_date,
                explicit_days,
                selected_event_id,
                filter_text,
                filter_focused,
                all_day_expanded,
            } => {
                let day_count = resolved_grid_day_count(
                    *explicit_days,
                    panel.max_width.units(),
                    self.mobile_compact_slots,
                );
                let (_, ordered) = build_time_grid_model(
                    anchor_date,
                    day_count,
                    selected_event_id.as_deref(),
                    filter_text,
                    *filter_focused,
                    *all_day_expanded,
                    &self.store,
                );
                if ordered.is_empty() {
                    return false;
                }
                let next_idx = match selected_event_id
                    .as_deref()
                    .and_then(|sel| ordered.iter().position(|id| id == sel))
                {
                    Some(cur) => {
                        let signed = cur as isize + delta;
                        signed.clamp(0, (ordered.len() - 1) as isize) as usize
                    }
                    None => {
                        if delta < 0 {
                            ordered.len() - 1
                        } else {
                            0
                        }
                    }
                };
                let next_id = ordered[next_idx].clone();
                self.calendar_grid_select_event(panel_id, &next_id, false)
            }
            PanelState::CalendarMonth { selected_date, .. } => {
                let Some(cur) = CivilDate::parse(selected_date) else {
                    return false;
                };
                let next = cur.add_days(delta as i64);
                self.calendar_month_select_date(panel_id, &next.format(), false)
            }
            _ => false,
        }
    }

    /// Selects a date cell in `calendar.month` (and opens Day Agenda when `open_day` is true).
    pub fn calendar_month_select_date(
        &mut self,
        panel_id: PanelId,
        date: &str,
        open_day: bool,
    ) -> bool {
        let Some(parsed) = CivilDate::parse(date) else {
            return false;
        };
        let filter_text = match self.panels.get_mut(&panel_id).map(|p| &mut p.state) {
            Some(PanelState::CalendarMonth {
                year,
                month,
                selected_date,
                filter_text,
                ..
            }) => {
                *year = parsed.year;
                *month = parsed.month;
                *selected_date = parsed.format();
                filter_text.clone()
            }
            _ => return false,
        };
        if self.focused_panel_id() != Some(panel_id) {
            self.focus_panel(panel_id);
        }
        if open_day {
            let arg = if filter_text.trim().is_empty() {
                format!("day:{}", parsed.format())
            } else {
                format!("day:{}|filter:{}", parsed.format(), filter_text.trim())
            };
            self.open_child_from(
                panel_id,
                NavTarget::new("calendar.agenda", arg, parsed.format()),
                false,
            );
        }
        true
    }

    /// Handles a 15-minute snapped drag-to-create gesture on empty `calendar.grid` space,
    /// registering a live draft block on the Time-Grid immediately and opening `calendar.draft`
    /// prefilled with `[start_min, end_min]` on `date` in `display_zone`.
    pub fn calendar_grid_drag_create(
        &mut self,
        panel_id: PanelId,
        date: &str,
        start_min: u16,
        end_min: u16,
    ) -> bool {
        let Some(parsed_date) = CivilDate::parse(date) else {
            return false;
        };
        let s = (start_min / 15 * 15).min(23 * 60 + 45);
        let e = (end_min.div_ceil(15) * 15)
            .max(s.saturating_add(15))
            .min(24 * 60);
        let (end_date_str, end_hm) = if e >= 1440 {
            (parsed_date.add_days(1).format(), "00:00".to_string())
        } else {
            (date.to_string(), format_hm(e))
        };
        let mut arg = format!(
            "new:start:{date}T{}|end:{end_date_str}T{end_hm}",
            format_hm(s)
        );
        if !self.store.calendar.display_zone.trim().is_empty() {
            arg.push_str("|zone:");
            arg.push_str(self.store.calendar.display_zone.trim());
        }
        let draft = crate::apps::calendar::build_initial_calendar_draft(&arg, &self.store);
        let did = draft.id.clone();
        upsert_store_draft(&mut self.store, &draft);
        self.open_child_from(
            panel_id,
            NavTarget::new("calendar.draft", format!("draft:{did}"), "New Event"),
            false,
        );
        true
    }

    /// Handles a 15-minute snapped drag-to-move or bottom-edge resize on a writable event in
    /// `calendar.grid`. For single non-recurring events without guests, emits `CalendarQuickReschedule`
    /// directly; for recurring or shared events, opens `calendar.draft` pre-updated so scope &
    /// guest notification stay explicit!
    pub fn calendar_grid_drag_reschedule(
        &mut self,
        panel_id: PanelId,
        event_id: &str,
        new_date: &str,
        new_start_min: u16,
        new_end_min: u16,
    ) -> bool {
        let Some(ev) = self
            .store
            .calendar
            .events
            .iter()
            .find(|e| e.id == event_id)
            .cloned()
        else {
            return false;
        };
        let Some(parsed_new_date) = CivilDate::parse(new_date) else {
            return false;
        };
        if !ev.can_edit || ev.is_special_event_type() {
            return false;
        }
        let s = (new_start_min / 15 * 15).min(23 * 60 + 45);
        let is_multi_day = ev.start_date != ev.end_date;
        let (end_date_str, end_min_val, new_end) = if is_multi_day {
            // Preserve the original multi-day duration rather than collapsing to one day.
            let orig_dur_mins = ((ev.end_ms - ev.start_ms) / 60_000).max(15) as u64;
            let total_mins = (s as u64).saturating_add(orig_dur_mins);
            let extra_days = (total_mins / 1440) as i64;
            let rem_min = (total_mins % 1440) as u16;
            let ed = parsed_new_date.add_days(extra_days).format();
            let iso = format!("{ed}T{}", format_hm(rem_min));
            (ed, rem_min, iso)
        } else {
            let e = (new_end_min.div_ceil(15) * 15)
                .max(s.saturating_add(15))
                .min(24 * 60);
            if e >= 1440 {
                let next_day = parsed_new_date.add_days(1).format();
                (next_day.clone(), 0u16, format!("{next_day}T00:00"))
            } else {
                (new_date.to_string(), e, format!("{new_date}T{}", format_hm(e)))
            }
        };
        let new_start = format!("{new_date}T{}", format_hm(s));
        // Drag coordinates are projected in `display_zone`, NEVER blindly in `ev.event_tz`!
        let drag_zone = if self.store.calendar.display_zone.trim().is_empty() {
            ev.event_tz.clone()
        } else {
            self.store.calendar.display_zone.clone()
        };

        if ev.is_recurring() || ev.attendees.len() > 1 {
            // Open draft pre-updated with the dragged slot while PRESERVING `ev.event_tz` so
            // dragging a New York weekly series in Berlin never rewrites its recurrence timezone!
            let mut draft = crate::apps::calendar::build_initial_calendar_draft(
                &format!("edit:{}", ev.id),
                &self.store,
            );
            if draft.is_locked() {
                // Existing draft for this event is already Saving/Saved/converting — open it
                // read-only without mutating its in-flight form or revision!
                let did = draft.id.clone();
                self.open_child_from(
                    panel_id,
                    NavTarget::new("calendar.draft", format!("draft:{did}"), "Reschedule Event"),
                    false,
                );
                return true;
            }
            let target_zone = if !ev.event_tz.trim().is_empty() {
                ev.event_tz.clone()
            } else {
                drag_zone.clone()
            };
            draft.form.all_day = false;
            draft.form.zone = target_zone.clone();
            if drag_zone == target_zone {
                draft.form.start = new_start.clone();
                draft.form.end = new_end.clone();
            } else if let Some((approx_start, approx_end)) = approximate_drag_in_event_zone(
                &ev,
                parsed_new_date,
                s,
                &end_date_str,
                end_min_val,
            ) {
                draft.form.start = approx_start;
                draft.form.end = approx_end;
            } else {
                draft.form.start = new_start.clone();
                draft.form.end = new_end.clone();
            }
            let needs_exact_tz_conversion =
                drag_zone != target_zone && self.store.calendar.live_mode;
            draft.pending_zone_conversion = needs_exact_tz_conversion;
            draft.revision = draft.revision.saturating_add(1);
            let did = draft.id.clone();
            let rev = draft.revision;
            upsert_store_draft(&mut self.store, &draft);
            if self.store.calendar.live_mode {
                self.effects.push(Effect::CalendarSaveDraft {
                    draft: Box::new(draft),
                });
                if needs_exact_tz_conversion {
                    // Exact chrono-tz DST-aware conversion queued immediately after SaveDraft in FIFO order;
                    // draft stays locked (`pending_zone_conversion = true`) until exact conversion resolves!
                    self.effects.push(Effect::CalendarConvertDraftZone {
                        draft_id: did.clone(),
                        expected_revision: rev,
                        from_zone: drag_zone,
                        to_zone: target_zone,
                        start_local: new_start,
                        end_local: new_end,
                    });
                }
            }
            self.open_child_from(
                panel_id,
                NavTarget::new("calendar.draft", format!("draft:{did}"), "Reschedule Event"),
                false,
            );
            return true;
        }

        // Optimistically update local event position and emit direct reschedule effect.
        if let Some(mut_ev) = self
            .store
            .calendar
            .events
            .iter_mut()
            .find(|e| e.id == event_id)
        {
            mut_ev.start_date = new_date.to_string();
            mut_ev.end_date = end_date_str.clone();
            mut_ev.start_min = s;
            mut_ev.end_min = if end_date_str != new_date && end_min_val == 0 {
                1440
            } else {
                end_min_val
            };
            mut_ev.all_day = false;
            mut_ev.time_label = format!("{} – {}", format_hm(s), format_hm(end_min_val));
            mut_ev.when_label = format!("{new_date} · {} ({drag_zone})", mut_ev.time_label);
            if self.store.calendar.live_mode {
                mut_ev.has_pending_op = true;
            }
        }
        self.effects.push(Effect::CalendarQuickReschedule {
            event_id: ev.id,
            etag: ev.etag,
            new_start,
            new_end,
            zone: drag_zone,
            scope: RecurrenceScope::This,
            notify: false,
        });
        true
    }

    /// Updates the filter text on `calendar.grid` or `calendar.month`.
    pub fn set_calendar_filter_text(&mut self, panel_id: PanelId, text: String) -> bool {
        match self.panels.get_mut(&panel_id).map(|p| &mut p.state) {
            Some(PanelState::CalendarGrid { filter_text, .. })
            | Some(PanelState::CalendarMonth { filter_text, .. }) => {
                *filter_text = text;
                true
            }
            _ => false,
        }
    }

    /// Updates the 15-minute snapped selected start time in `calendar.availability` (returns `true`
    /// ONLY when the snapped slot actually changed so 10,000-move pointer drags stay zero-waste!).
    pub fn calendar_tracks_select_slot(&mut self, panel_id: PanelId, raw_start_min: u16) -> bool {
        let Some(PanelState::CalendarAvailability {
            window_start_min,
            window_end_min,
            duration_mins,
            selected_start_min,
            ..
        }) = self.panels.get_mut(&panel_id).map(|p| &mut p.state)
        else {
            return false;
        };
        let snapped = (raw_start_min / 15) * 15;
        let max_start = window_end_min
            .saturating_sub(*duration_mins)
            .max(*window_start_min);
        let clamped = snapped.clamp(*window_start_min, max_start);
        let clamped_snapped = (clamped / 15) * 15;
        if clamped_snapped == *selected_start_min {
            return false;
        }
        *selected_start_min = clamped_snapped;
        true
    }
}

fn parse_iso_local_mins(iso: &str) -> Option<(CivilDate, u16)> {
    let (d, t) = iso.split_once('T')?;
    let date = CivilDate::parse(d)?;
    let mins = crate::calendar_model::parse_hm(t)?;
    Some((date, mins))
}

fn shift_civil_mins(date: CivilDate, mins: u16, delta_mins: i64) -> String {
    let total = (mins as i64).saturating_add(delta_mins);
    let extra_days = total.div_euclid(1440);
    let rem = total.rem_euclid(1440) as u16;
    let nd = date.add_days(extra_days);
    format!("{}T{}", nd.format(), format_hm(rem))
}

/// Immediately shifts an event's `event_tz` wall times (`event_start_iso`) by the same civil delta
/// dragged in `display_zone`, so the draft immediately opens in `ev.event_tz` even before
/// `Effect::CalendarConvertDraftZone` refines any DST transition boundary via `chrono-tz`.
fn approximate_drag_in_event_zone(
    ev: &crate::calendar_model::CalendarEventRecord,
    new_disp_date: CivilDate,
    new_disp_start_min: u16,
    new_disp_end_date: &str,
    new_disp_end_min: u16,
) -> Option<(String, String)> {
    let old_disp_date = CivilDate::parse(&ev.start_date)?;
    let end_disp_date = CivilDate::parse(new_disp_end_date)?;
    let (ev_date, ev_min) = parse_iso_local_mins(&ev.event_start_iso)?;
    let delta_start_mins = (new_disp_date.to_days_since_epoch()
        - old_disp_date.to_days_since_epoch())
        * 1440
        + (new_disp_start_min as i64 - ev.start_min as i64);
    let new_dur_mins = ((end_disp_date.to_days_since_epoch()
        - new_disp_date.to_days_since_epoch())
        * 1440
        + (new_disp_end_min as i64 - new_disp_start_min as i64))
        .max(15);
    let approx_start = shift_civil_mins(ev_date, ev_min, delta_start_mins);
    let approx_end = shift_civil_mins(ev_date, ev_min, delta_start_mins + new_dur_mins);
    Some((approx_start, approx_end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar_model::CalendarDraftLifecycle;
    use crate::panel::PanelKey;

    #[test]
    fn recurring_grid_drag_preserves_event_tz_and_emits_zone_conversion() {
        let mut st = ShellState::demo();
        st.store.calendar.live_mode = true;
        st.store.calendar.display_zone = "Europe/Berlin".into();
        let mut ev = st.store.calendar.events[0].clone();
        ev.id = "rec-ny-1".into();
        ev.recurring_event_id = Some("master-ny".into());
        ev.can_edit = true;
        ev.all_day = false;
        ev.start_date = "2026-06-15".into();
        ev.end_date = "2026-06-15".into();
        ev.start_min = 15 * 60;
        ev.end_min = 16 * 60;
        ev.event_tz = "America/New_York".into();
        ev.event_start_iso = "2026-06-15T09:00".into();
        ev.event_end_iso = "2026-06-15T10:00".into();
        st.store.calendar.events.push(ev);

        st.launch_into_main(PanelKey::new("calendar.grid", "default"));
        let grid_pid = st.focused_panel_id().unwrap();
        st.effects.drain_pending_with_ids();

        // Drag from Berlin 15:00-16:00 on 06-15 to Berlin 16:00-17:30 on 06-16.
        assert!(st.calendar_grid_drag_reschedule(
            grid_pid,
            "rec-ny-1",
            "2026-06-16",
            16 * 60,
            17 * 60 + 30
        ));

        let draft = st
            .store
            .calendar
            .drafts
            .iter()
            .find(|d| d.event_id.as_deref() == Some("rec-ny-1"))
            .expect("draft opened for recurring event");
        assert_eq!(draft.form.zone, "America/New_York");
        assert_eq!(draft.form.start, "2026-06-16T10:00");
        assert_eq!(draft.form.end, "2026-06-16T11:30");
        assert!(
            draft.pending_zone_conversion,
            "Cross-TZ draft must remain locked until exact chrono-tz conversion completes"
        );
        assert!(draft.is_locked());

        let effects: Vec<Effect> = st
            .effects
            .drain_pending_with_ids()
            .into_iter()
            .map(|(_, e)| e)
            .collect();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::CalendarConvertDraftZone { to_zone, .. } if to_zone == "America/New_York")),
            "Expected CalendarConvertDraftZone effect, got {effects:?}"
        );
    }

    #[test]
    fn saving_and_saved_drafts_freeze_all_edits_and_skip_autosave() {
        let mut st = ShellState::demo();
        st.store.calendar.live_mode = true;
        st.launch_into_main(PanelKey::new("calendar.draft", "new:"));
        let pid = st.focused_panel_id().unwrap();

        assert!(st.set_panel_form_field(pid, "title", "Sprint Planning".into()));
        st.run_panel_action(pid, "cal_draft.save");
        st.effects.drain_pending_with_ids();

        let p = st.panels.get(&pid).unwrap();
        assert!(!p.is_editable());
        assert!(!p.supports_local_undo());
        // While Saving, every mutation API MUST return false and leave the form frozen!
        assert!(!st.set_panel_form_field(pid, "title", "Mutated Mid-Save".into()));
        assert!(!st.select_panel_form_option(pid, "busy", "free"));
        assert!(!st.toggle_panel_form_field(pid, "all_day"));
        assert!(!st.panels.get_mut(&pid).unwrap().set_editor_text("extra".into()));
        assert_eq!(st.enqueue_dirty_calendar_draft_saves(), 0);

        if let PanelState::CalendarDraft { draft, .. } = &st.panels.get(&pid).unwrap().state {
            assert_eq!(draft.lifecycle, CalendarDraftLifecycle::Saving);
            assert_eq!(draft.form.title, "Sprint Planning");
        } else {
            panic!("expected CalendarDraft panel");
        }
    }

    #[test]
    fn drag_create_shows_live_draft_block_on_grid_updates_with_title_and_cleans_up_if_abandoned() {
        let mut st = ShellState::demo();
        st.launch_into_main(PanelKey::new("calendar.grid", "default"));
        let grid_pid = st.focused_panel_id().unwrap();
        let today = st.store.calendar.today_date.clone();

        // 1. Releasing a drag-create immediately keeps a visible `is_draft` block on the Time-Grid!
        assert!(st.calendar_grid_drag_create(grid_pid, &today, 14 * 60, 15 * 60 + 30));
        let draft_pid = st.focused_panel_id().unwrap();
        assert_ne!(draft_pid, grid_pid);

        let grid_blocks = |s: &ShellState| -> Vec<crate::calendar_model::TimeGridBlock> {
            let v = s.panel_view(grid_pid).unwrap();
            v.document
                .bricks
                .into_iter()
                .find_map(|b| match b {
                    crate::ui::Brick::TimeGrid(m) => Some(m.blocks),
                    _ => None,
                })
                .unwrap_or_default()
        };
        let b1 = grid_blocks(&st);
        let d_blk = b1.iter().find(|b| b.is_draft).expect("draft block visible on grid");
        assert_eq!(d_blk.title, "New Event");
        assert_eq!(d_blk.start_min, 14 * 60);
        assert_eq!(d_blk.end_min, 15 * 60 + 30);

        // 2. Typing title in the Draft panel updates the Time-Grid block LIVE!
        assert!(st.set_panel_form_field(draft_pid, "title", "Coffee with Maya".into()));
        let b2 = grid_blocks(&st);
        let d_blk2 = b2.iter().find(|b| b.is_draft).expect("updated draft block");
        assert_eq!(d_blk2.title, "Coffee with Maya");

        // 3. Starting another untouched untitled drag-create and closing it cleans up its grid block.
        assert!(st.calendar_grid_drag_create(grid_pid, &today, 16 * 60, 16 * 60 + 30));
        let untitled_pid = st.focused_panel_id().unwrap();
        assert_eq!(
            grid_blocks(&st).iter().filter(|b| b.is_draft).count(),
            2
        );
        st.close_panel(untitled_pid);
        assert_eq!(
            grid_blocks(&st).iter().filter(|b| b.is_draft).count(),
            1,
            "Abandoning untouched untitled drag-create must clear its preview block"
        );
    }
}
