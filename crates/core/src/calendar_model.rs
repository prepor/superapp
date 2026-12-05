//! Pure, platform-agnostic Calendar domain models, spatial brick view models (`TimeGridModel`,
//! `MonthGridModel`, `TimeTracksModel`), deterministic overlap packing, universal video-call
//! link extraction, and calendar date arithmetic shared across `superapp-core`, `superapp-calendar`,
//! macOS GPUI, and Android Galaxy Fold 8.

use std::collections::BTreeMap;

use crate::ui::RichDoc;

// =============================================================================
// Domain Records (hydrated from `superapp.db` or demo fixtures)
// =============================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CalendarAccessRole {
    Owner,
    Writer,
    #[default]
    Reader,
    FreeBusyReader,
}

impl CalendarAccessRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Writer => "writer",
            Self::Reader => "reader",
            Self::FreeBusyReader => "freeBusyReader",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "owner" => Self::Owner,
            "writer" => Self::Writer,
            "freebusyreader" | "free_busy_reader" => Self::FreeBusyReader,
            _ => Self::Reader,
        }
    }

    pub fn is_writable(self) -> bool {
        matches!(self, Self::Owner | Self::Writer)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RsvpStatus {
    #[default]
    None,
    NeedsAction,
    Accepted,
    Tentative,
    Declined,
}

impl RsvpStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::NeedsAction => "needsAction",
            Self::Accepted => "accepted",
            Self::Tentative => "tentative",
            Self::Declined => "declined",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "needsaction" | "needs_action" => Self::NeedsAction,
            "accepted" => Self::Accepted,
            "tentative" => Self::Tentative,
            "declined" => Self::Declined,
            _ => Self::None,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::NeedsAction => "Needs reply",
            Self::Accepted => "Going",
            Self::Tentative => "Maybe",
            Self::Declined => "Declined",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::Accepted => "✓",
            Self::Tentative => "?",
            Self::Declined => "×",
            Self::NeedsAction => "·",
            Self::None => "",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RecurrenceScope {
    #[default]
    This,
    Following,
    All,
}

impl RecurrenceScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::This => "this",
            Self::Following => "following",
            Self::All => "all",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Self::All,
            "following" | "this_and_following" => Self::Following,
            _ => Self::This,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::This => "This event",
            Self::Following => "This & following",
            Self::All => "All events",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CalendarDraftLifecycle {
    #[default]
    Draft,
    Saving,
    Saved,
    Conflict,
    Failed,
}

impl CalendarDraftLifecycle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Saving => "saving",
            Self::Saved => "saved",
            Self::Conflict => "conflict",
            Self::Failed => "failed",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "saving" => Self::Saving,
            "saved" => Self::Saved,
            "conflict" => Self::Conflict,
            "failed" => Self::Failed,
            _ => Self::Draft,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Draft => "Draft",
            Self::Saving => "Saving…",
            Self::Saved => "Saved",
            Self::Conflict => "Conflict",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CalendarSourceRecord {
    pub id: String,
    pub account_id: String,
    pub account_email: String,
    pub remote_id: String,
    pub title: String,
    pub time_zone: String,
    pub access_role: CalendarAccessRole,
    pub is_primary: bool,
    pub supports_meet: bool,
    pub visible: bool,
    pub last_synced_label: String,
    pub last_error: Option<String>,
}

impl CalendarSourceRecord {
    pub fn writable(&self) -> bool {
        self.access_role.is_writable()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CalendarAttendee {
    pub email: String,
    pub display_name: String,
    pub response: RsvpStatus,
    #[cfg_attr(feature = "serde", serde(default))]
    pub optional: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub organizer: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub is_self: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub resource: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CalendarEventRecord {
    pub id: String,
    pub source_id: String,
    pub account_id: String,
    pub account_email: String,
    pub calendar_title: String,
    pub remote_id: String,
    pub ical_uid: String,
    pub recurring_event_id: Option<String>,
    pub title: String,
    pub start_ms: i64,
    pub end_ms: i64,
    /// Local date `YYYY-MM-DD` in display zone (or all-day start date).
    pub start_date: String,
    /// Exclusive end date `YYYY-MM-DD` for all-day events, or end local date for timed events.
    pub end_date: String,
    /// Minutes from midnight (`0..1440`) on `start_date` in display zone (0 for all-day).
    pub start_min: u16,
    /// Minutes from midnight (`0..=1440`) on `end_date` in display zone (1440 for all-day).
    pub end_min: u16,
    pub all_day: bool,
    pub event_tz: String,
    /// Authoritative start wall-time (`YYYY-MM-DDTHH:MM`) in `event_tz` (for edit/save fidelity when
    /// `event_tz != display_zone`). Empty falls back to `start_date`/`start_min`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub event_start_iso: String,
    /// Authoritative end wall-time (`YYYY-MM-DDTHH:MM`) in `event_tz`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub event_end_iso: String,
    pub time_label: String,
    pub when_label: String,
    pub location: String,
    pub description_plain: String,
    pub description_doc: Option<RichDoc>,
    pub organizer_email: String,
    pub organizer_name: String,
    pub attendees: Vec<CalendarAttendee>,
    pub self_response: RsvpStatus,
    pub status: String,
    pub event_type: String,
    pub visibility: String,
    pub transparent: bool,
    pub recurrence_summary: String,
    pub recurrence_rules: Vec<String>,
    pub reminders_summary: String,
    pub video_url: Option<String>,
    pub video_provider: Option<String>,
    pub html_link: Option<String>,
    pub etag: String,
    pub is_primary_calendar: bool,
    pub can_edit: bool,
    pub can_rsvp: bool,
    pub can_delete: bool,
    pub is_organizer: bool,
    pub guests_can_modify: bool,
    pub guests_can_invite: bool,
    pub guests_can_see_other_guests: bool,
    pub has_pending_op: bool,
    pub pending_op_error: Option<String>,
}

impl CalendarEventRecord {
    pub fn is_recurring(&self) -> bool {
        self.recurring_event_id
            .as_deref()
            .is_some_and(|s| !s.is_empty())
            || !self.recurrence_rules.is_empty()
    }

    pub fn is_special_event_type(&self) -> bool {
        !self.event_type.is_empty() && self.event_type != "default"
    }

    pub fn is_declined(&self) -> bool {
        self.self_response == RsvpStatus::Declined
    }

    pub fn needs_reply(&self) -> bool {
        self.can_rsvp && self.self_response == RsvpStatus::NeedsAction
    }

    /// Returns true if this event overlaps local calendar date `day` (`YYYY-MM-DD`).
    pub fn overlaps_date(&self, day: &str) -> bool {
        if self.all_day {
            day >= self.start_date.as_str() && day < self.end_date.as_str()
        } else {
            day >= self.start_date.as_str() && day <= self.end_date.as_str()
        }
    }
}

/// Editable local draft form state (shared identically by UI editor and Agent draft tools).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CalendarDraftForm {
    pub title: String,
    pub source_id: String,
    pub all_day: bool,
    pub start: String,
    pub end: String,
    pub zone: String,
    pub guests: String,
    pub location: String,
    pub notes: String,
    pub meet: bool,
    pub recurrence: String,
    pub recurrence_preset: String,
    pub scope: RecurrenceScope,
    pub busy: bool,
    pub visibility: String,
    pub reminders: String,
    pub notify: bool,
    pub guests_can_modify: bool,
    pub guests_can_invite: bool,
    pub guests_can_see_other_guests: bool,
}

impl Default for CalendarDraftForm {
    fn default() -> Self {
        Self {
            title: String::new(),
            source_id: String::new(),
            all_day: false,
            start: String::new(),
            end: String::new(),
            zone: "UTC".into(),
            guests: String::new(),
            location: String::new(),
            notes: String::new(),
            meet: false,
            recurrence: String::new(),
            recurrence_preset: "none".into(),
            scope: RecurrenceScope::This,
            busy: true,
            visibility: "default".into(),
            reminders: "default".into(),
            notify: true,
            guests_can_modify: false,
            guests_can_invite: true,
            guests_can_see_other_guests: true,
        }
    }
}

impl CalendarDraftForm {
    pub fn has_guests(&self) -> bool {
        self.guests
            .split(',')
            .any(|g| !g.trim().trim_start_matches('?').is_empty())
    }

    pub fn from_event(ev: &CalendarEventRecord) -> Self {
        let guests = ev
            .attendees
            .iter()
            .filter(|a| !a.is_self && !a.organizer)
            .map(|a| {
                if a.optional {
                    format!("?{}", a.email)
                } else {
                    a.email.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let start = if ev.all_day {
            ev.start_date.clone()
        } else if !ev.event_start_iso.is_empty() {
            ev.event_start_iso.clone()
        } else {
            format!("{}T{}", ev.start_date, format_hm(ev.start_min))
        };
        let end = if ev.all_day {
            ev.end_date.clone()
        } else if !ev.event_end_iso.is_empty() {
            ev.event_end_iso.clone()
        } else if ev.end_min >= 1440 {
            let next_day = CivilDate::parse(&ev.end_date)
                .map(|d| d.add_days(1).format())
                .unwrap_or_else(|| ev.end_date.clone());
            format!("{next_day}T00:00")
        } else {
            format!("{}T{}", ev.end_date, format_hm(ev.end_min))
        };
        let recurrence = ev.recurrence_rules.join("\n");
        let recurrence_preset = classify_recurrence_preset(&recurrence).to_string();
        Self {
            title: ev.title.clone(),
            source_id: ev.source_id.clone(),
            all_day: ev.all_day,
            start,
            end,
            zone: ev.event_tz.clone(),
            guests,
            location: ev.location.clone(),
            notes: ev.description_plain.clone(),
            meet: ev.video_provider.as_deref() == Some("Google Meet"),
            recurrence,
            recurrence_preset,
            scope: RecurrenceScope::This,
            busy: !ev.transparent,
            visibility: if ev.visibility.is_empty() {
                "default".into()
            } else {
                ev.visibility.clone()
            },
            reminders: if ev.reminders_summary.is_empty() {
                "default".into()
            } else {
                ev.reminders_summary.clone()
            },
            notify: !ev.attendees.is_empty(),
            guests_can_modify: ev.guests_can_modify,
            guests_can_invite: ev.guests_can_invite,
            guests_can_see_other_guests: ev.guests_can_see_other_guests,
        }
    }

    /// 3-way field-level rebase onto a newer server version after a `412 Conflict`:
    /// starts from `server` and re-applies ONLY the fields the user explicitly changed
    /// relative to `orig`, preserving concurrent server edits (e.g. RSVPs, added guests,
    /// rescheduled times, updated location/description).
    pub fn rebase_onto_server(
        &self,
        orig: &CalendarDraftForm,
        server: &CalendarDraftForm,
    ) -> CalendarDraftForm {
        let mut merged = server.clone();
        if self.title != orig.title {
            merged.title = self.title.clone();
        }
        if self.source_id != orig.source_id {
            merged.source_id = self.source_id.clone();
        }
        if self.all_day != orig.all_day {
            merged.all_day = self.all_day;
        }
        if self.start != orig.start {
            merged.start = self.start.clone();
        }
        if self.end != orig.end {
            merged.end = self.end.clone();
        }
        if self.zone != orig.zone {
            merged.zone = self.zone.clone();
        }
        merged.guests = merge_guest_lists_3way(&orig.guests, &self.guests, &server.guests);
        if self.location != orig.location {
            merged.location = self.location.clone();
        }
        if self.notes != orig.notes {
            merged.notes = self.notes.clone();
        }
        if self.meet != orig.meet {
            merged.meet = self.meet;
        }
        if self.recurrence != orig.recurrence {
            merged.recurrence = self.recurrence.clone();
            merged.recurrence_preset = self.recurrence_preset.clone();
        } else if self.recurrence_preset != orig.recurrence_preset {
            merged.recurrence_preset = self.recurrence_preset.clone();
        }
        // Always keep the user's chosen recurrence edit scope (`this`/`following`/`all`).
        merged.scope = self.scope;
        if self.busy != orig.busy {
            merged.busy = self.busy;
        }
        if self.visibility != orig.visibility {
            merged.visibility = self.visibility.clone();
        }
        if self.reminders != orig.reminders {
            merged.reminders = self.reminders.clone();
        }
        if self.notify != orig.notify {
            merged.notify = self.notify;
        }
        if self.guests_can_modify != orig.guests_can_modify {
            merged.guests_can_modify = self.guests_can_modify;
        }
        if self.guests_can_invite != orig.guests_can_invite {
            merged.guests_can_invite = self.guests_can_invite;
        }
        if self.guests_can_see_other_guests != orig.guests_can_see_other_guests {
            merged.guests_can_see_other_guests = self.guests_can_see_other_guests;
        }
        merged
    }
}

fn parse_guest_tokens(csv: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in csv.split([',', ';', '\n']) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (optional, email_raw) = if let Some(rest) = trimmed.strip_prefix('?') {
            (true, rest.trim())
        } else {
            (false, trimmed)
        };
        if email_raw.is_empty() {
            continue;
        }
        let key = email_raw.to_ascii_lowercase();
        if seen.insert(key.clone()) {
            out.push((key, optional));
        }
    }
    out
}

fn merge_guest_lists_3way(orig_csv: &str, user_csv: &str, server_csv: &str) -> String {
    let orig_tokens = parse_guest_tokens(orig_csv);
    let user_tokens = parse_guest_tokens(user_csv);
    if orig_tokens == user_tokens {
        return server_csv.to_string();
    }
    let orig_map: std::collections::HashMap<String, bool> = orig_tokens.into_iter().collect();
    let user_map: std::collections::HashMap<String, bool> =
        user_tokens.iter().cloned().collect();
    let mut merged: Vec<(String, bool)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (email, server_opt) in parse_guest_tokens(server_csv) {
        if orig_map.contains_key(&email) && !user_map.contains_key(&email) {
            // User explicitly removed this guest.
            continue;
        }
        let opt = match (orig_map.get(&email), user_map.get(&email)) {
            (Some(orig_opt), Some(user_opt)) if orig_opt != user_opt => *user_opt,
            (None, Some(user_opt)) => *user_opt,
            _ => server_opt,
        };
        if seen.insert(email.clone()) {
            merged.push((email, opt));
        }
    }
    for (email, user_opt) in user_tokens {
        if seen.insert(email.clone()) {
            merged.push((email, user_opt));
        }
    }
    merged
        .into_iter()
        .map(|(email, opt)| if opt { format!("?{email}") } else { email })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn classify_recurrence_preset(rule: &str) -> &'static str {
    let trimmed = rule.trim();
    if trimmed.is_empty() {
        return "none";
    }
    let upper = trimmed.to_ascii_uppercase();
    if upper == "RRULE:FREQ=DAILY" {
        "daily"
    } else if upper == "RRULE:FREQ=WEEKLY" {
        "weekly"
    } else if upper == "RRULE:FREQ=MONTHLY" {
        "monthly"
    } else if upper == "RRULE:FREQ=YEARLY" {
        "yearly"
    } else {
        "custom"
    }
}

pub fn recurrence_for_preset(preset: &str, current: &str) -> String {
    match preset {
        "none" => String::new(),
        "daily" => "RRULE:FREQ=DAILY".into(),
        "weekly" => "RRULE:FREQ=WEEKLY".into(),
        "monthly" => "RRULE:FREQ=MONTHLY".into(),
        "yearly" => "RRULE:FREQ=YEARLY".into(),
        _ => current.to_string(),
    }
}

/// Canonical guest fingerprint used across Core, CalendarEngine, and Agents to verify that
/// a FreeBusy availability result still matches the draft's current attendee list.
pub fn draft_guest_fingerprint(guests_csv: &str) -> String {
    let mut emails: Vec<String> = guests_csv
        .split([',', ';', '\n'])
        .map(|raw| raw.trim().trim_start_matches('?').trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    emails.sort();
    emails.dedup();
    emails.join(",")
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CalendarDraftRecord {
    pub id: String,
    pub event_id: Option<String>,
    pub revision: i64,
    pub form: CalendarDraftForm,
    /// Original plain notes snapshot when an edit draft was opened; unchanged notes skip overwriting
    /// Google's rich HTML description on time/title-only edits.
    #[cfg_attr(feature = "serde", serde(default))]
    pub initial_notes: String,
    /// Original form snapshot when an edit draft was opened (or last reloaded/rebased), enabling
    /// lossless 3-way conflict rebase that preserves concurrent server edits and attendees.
    #[cfg_attr(feature = "serde", serde(default))]
    pub initial_form: Option<Box<CalendarDraftForm>>,
    /// Deterministic base32hex Google event ID persisted on create drafts so retries/repeat saves
    /// never duplicate the remote event.
    #[cfg_attr(feature = "serde", serde(default))]
    pub client_event_id: Option<String>,
    pub base_etag: String,
    /// Latest server ETag discovered after a `412 Conflict`, allowing one-click rebase.
    #[cfg_attr(feature = "serde", serde(default))]
    pub conflict_remote_etag: Option<String>,
    /// True while a cross-timezone drag conversion (`Effect::CalendarConvertDraftZone`) is in flight;
    /// locks editing and committing until exact `chrono-tz` instants resolve or fail closed.
    #[cfg_attr(feature = "serde", serde(default))]
    pub pending_zone_conversion: bool,
    pub lifecycle: CalendarDraftLifecycle,
    pub last_error: Option<String>,
    pub last_op_id: Option<String>,
    pub can_retry_op: bool,
    pub is_recurring_event: bool,
    pub meet_status_label: Option<String>,
    pub updated_at_ms: i64,
}

impl CalendarDraftRecord {
    /// Blank non-demo placeholder used while a persisted `calendar.draft` panel awaits initial
    /// live `CalendarHydration`.
    pub fn blank_placeholder(id: String) -> Self {
        Self {
            id,
            event_id: None,
            revision: 0,
            form: CalendarDraftForm::default(),
            initial_notes: String::new(),
            initial_form: None,
            client_event_id: None,
            base_etag: String::new(),
            conflict_remote_etag: None,
            pending_zone_conversion: false,
            lifecycle: CalendarDraftLifecycle::Draft,
            last_error: None,
            last_op_id: None,
            can_retry_op: false,
            is_recurring_event: false,
            meet_status_label: None,
            updated_at_ms: 0,
        }
    }

    /// True when the draft must reject edits and commits (saving, already saved, or awaiting
    /// exact cross-timezone conversion from `CalendarEngine`).
    pub fn is_locked(&self) -> bool {
        self.pending_zone_conversion
            || matches!(
                self.lifecycle,
                CalendarDraftLifecycle::Saving | CalendarDraftLifecycle::Saved
            )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CalendarSyncStatus {
    pub window_start_date: String,
    pub window_end_date: String,
    pub syncing: bool,
    pub last_synced_label: String,
    pub last_error: Option<String>,
    pub pending_ops_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CalendarAvailabilityRecord {
    pub id: String,
    pub draft_id: String,
    pub account_id: String,
    pub date: String,
    pub window_start_min: u16,
    pub window_end_min: u16,
    pub duration_mins: u16,
    pub zone: String,
    pub guests_fingerprint: String,
    pub state: String, // "pending" | "ready" | "failed"
    pub checked_at_ms: i64,
    pub last_error: Option<String>,
    pub tracks: Vec<AvailabilityTrack>,
}

/// Snapshot hydrated from `crates/calendar` into `superapp-core`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CalendarHydration {
    pub live_mode: bool,
    pub display_zone: String,
    pub today_date: String,
    pub now_min: u16,
    pub now_ms: i64,
    pub sources: Vec<CalendarSourceRecord>,
    pub events: Vec<CalendarEventRecord>,
    pub drafts: Vec<CalendarDraftRecord>,
    pub availabilities: Vec<CalendarAvailabilityRecord>,
    pub known_locations: Vec<String>,
    pub known_guests: Vec<String>,
    pub sync: CalendarSyncStatus,
}

impl CalendarHydration {
    pub fn writable_sources(&self) -> Vec<&CalendarSourceRecord> {
        self.sources.iter().filter(|s| s.writable()).collect()
    }

    pub fn default_writable_source(&self) -> Option<&CalendarSourceRecord> {
        self.sources
            .iter()
            .find(|s| s.writable() && s.is_primary)
            .or_else(|| self.sources.iter().find(|s| s.writable()))
    }
}

// =============================================================================
// Universal Spatial Brick Models (`TimeGrid`, `MonthGrid`, `TimeTracks`)
// =============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimeGridDayCol {
    pub date: String,
    pub weekday_short: String,
    pub day_num: String,
    pub is_today: bool,
    pub is_weekend: bool,
    pub is_selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimeGridAllDayItem {
    pub event_id: String,
    pub title: String,
    pub calendar_label: String,
    pub start_col: u8,
    pub span_cols: u8,
    pub row_slot: u8,
    pub is_selected: bool,
    pub needs_reply: bool,
    pub declined: bool,
    pub read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimeGridBlock {
    pub event_id: String,
    pub title: String,
    pub time_label: String,
    pub calendar_label: String,
    pub video_provider: Option<String>,
    pub col: u8,
    pub start_min: u16,
    pub end_min: u16,
    pub lane: u8,
    pub lane_count: u8,
    pub is_selected: bool,
    pub is_primary_cal: bool,
    pub is_transparent: bool,
    pub needs_reply: bool,
    pub declined: bool,
    pub read_only: bool,
    pub can_drag: bool,
    pub is_recurring: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub is_draft: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimeGridModel {
    pub days: Vec<TimeGridDayCol>,
    pub all_day_items: Vec<TimeGridAllDayItem>,
    pub all_day_overflow: u16,
    pub all_day_expanded: bool,
    pub blocks: Vec<TimeGridBlock>,
    pub now_col: Option<u8>,
    pub now_min: Option<u16>,
    pub display_zone: String,
    pub filter_text: String,
    pub filter_focused: bool,
    pub filter_errors: Vec<String>,
    pub day_count_label: String,
    pub status_line: String,
    pub loading: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MonthEventChip {
    pub event_id: String,
    pub title: String,
    pub time_prefix: String,
    pub is_selected: bool,
    pub is_primary_cal: bool,
    pub needs_reply: bool,
    pub declined: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MonthDayCell {
    pub date: String,
    pub day_num: u8,
    pub in_month: bool,
    pub is_today: bool,
    pub is_weekend: bool,
    pub is_selected: bool,
    pub events: Vec<MonthEventChip>,
    pub overflow_count: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MonthGridModel {
    pub year: i32,
    pub month: u32,
    pub month_label: String,
    pub cells: Vec<MonthDayCell>,
    pub filter_text: String,
    pub filter_focused: bool,
    pub filter_errors: Vec<String>,
    pub status_line: String,
    pub loading: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TrackCoverage {
    #[default]
    Checked,
    Unknown,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackBusyBlock {
    pub start_min: u16,
    pub end_min: u16,
    pub title: String,
    pub time_label: String,
    pub location: String,
    pub calendar_label: String,
    pub is_private: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AvailabilityTrack {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub coverage: TrackCoverage,
    #[cfg_attr(feature = "serde", serde(default))]
    pub optional: bool,
    pub busy: Vec<TrackBusyBlock>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SuggestedTimeSlot {
    pub start_min: u16,
    pub end_min: u16,
    pub label: String,
    pub all_checked: bool,
    pub is_selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimeTracksModel {
    pub date: String,
    pub window_start_min: u16,
    pub window_end_min: u16,
    pub selected_start_min: u16,
    pub duration_mins: u16,
    pub display_zone: String,
    pub coverage_summary: String,
    pub overlap_warnings: Vec<String>,
    pub stale: bool,
    pub loading: bool,
    pub tracks: Vec<AvailabilityTrack>,
    pub suggestions: Vec<SuggestedTimeSlot>,
}

// =============================================================================
// Pure Deterministic Calendar Math, Overlap Packing & Video Link Extraction
// =============================================================================

pub fn format_hm(mins: u16) -> String {
    let clamped = mins.min(24 * 60);
    format!("{:02}:{:02}", clamped / 60, clamped % 60)
}

pub fn parse_hm(raw: &str) -> Option<u16> {
    let mut parts = raw.trim().split(':');
    let h: u16 = parts.next()?.parse().ok()?;
    let m: u16 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || h > 24 || m >= 60 || (h == 24 && m > 0) {
        return None;
    }
    Some(h * 60 + m)
}

/// Pure civil date (`YYYY-MM-DD`) arithmetic (Howard Hinnant's proleptic Gregorian algorithm —
/// zero OS / chrono dependency inside `superapp-core`!).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CivilDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl CivilDate {
    pub fn parse(s: &str) -> Option<Self> {
        let trimmed = s.trim();
        let date_part = trimmed.split('T').next()?;
        let mut parts = date_part.split('-');
        let year: i32 = parts.next()?.parse().ok()?;
        let month: u32 = parts.next()?.parse().ok()?;
        let day: u32 = parts.next()?.parse().ok()?;
        if parts.next().is_some() || !(1..=12).contains(&month) {
            return None;
        }
        let max_d = days_in_month(year, month);
        if day == 0 || day > max_d {
            return None;
        }
        Some(Self { year, month, day })
    }

    pub fn format(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn to_days_since_epoch(self) -> i64 {
        let y = self.year as i64 - if self.month <= 2 { 1 } else { 0 };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = (y - era * 400) as u64;
        let m = self.month as u64;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + self.day as u64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe as i64 - 719_468
    }

    pub fn from_days_since_epoch(z: i64) -> Self {
        let z = z + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
        let year = (y + if month <= 2 { 1 } else { 0 }) as i32;
        Self { year, month, day }
    }

    pub fn add_days(self, delta: i64) -> Self {
        Self::from_days_since_epoch(self.to_days_since_epoch() + delta)
    }

    /// ISO weekday: 0 = Monday .. 6 = Sunday.
    pub fn weekday_mon0(self) -> u32 {
        // 1970-01-01 was Thursday (mon0 = 3).
        (self.to_days_since_epoch() + 3).rem_euclid(7) as u32
    }

    pub fn monday_of_week(self) -> Self {
        self.add_days(-(self.weekday_mon0() as i64))
    }

    pub fn weekday_short(self) -> &'static str {
        match self.weekday_mon0() {
            0 => "Mon",
            1 => "Tue",
            2 => "Wed",
            3 => "Thu",
            4 => "Fri",
            5 => "Sat",
            _ => "Sun",
        }
    }

    pub fn weekday_long(self) -> &'static str {
        match self.weekday_mon0() {
            0 => "Monday",
            1 => "Tuesday",
            2 => "Wednesday",
            3 => "Thursday",
            4 => "Friday",
            5 => "Saturday",
            _ => "Sunday",
        }
    }

    pub fn month_short(self) -> &'static str {
        month_short_name(self.month)
    }

    pub fn month_long(self) -> &'static str {
        month_long_name(self.month)
    }

    pub fn is_weekend(self) -> bool {
        self.weekday_mon0() >= 5
    }

    pub fn add_months(self, delta: i32) -> Self {
        let total = self.year * 12 + (self.month as i32 - 1) + delta;
        let year = total.div_euclid(12);
        let month = (total.rem_euclid(12) + 1) as u32;
        let day = self.day.min(days_in_month(year, month));
        Self { year, month, day }
    }

    pub fn section_label(self, today: Option<Self>) -> String {
        let prefix = match today {
            Some(t) if t == self => "Today · ",
            Some(t) if t.add_days(1) == self => "Tomorrow · ",
            Some(t) if t.add_days(-1) == self => "Yesterday · ",
            _ => "",
        };
        format!(
            "{prefix}{} {} {}",
            self.weekday_long(),
            self.day,
            self.month_long()
        )
    }
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

pub fn month_short_name(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    }
}

pub fn month_long_name(month: u32) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        _ => "December",
    }
}

/// Deterministic overlap lane packing for timed blocks within a single day column.
/// Assigns each block `(lane, lane_count)` so overlapping intervals share horizontal space cleanly.
pub fn pack_day_column_lanes(blocks: &mut [TimeGridBlock]) {
    if blocks.is_empty() {
        return;
    }
    // Group indices by `col`.
    let mut by_col: BTreeMap<u8, Vec<usize>> = BTreeMap::new();
    for (idx, b) in blocks.iter().enumerate() {
        by_col.entry(b.col).or_default().push(idx);
    }

    for mut indices in by_col.into_values() {
        indices.sort_by(|&a, &b| {
            let ba = &blocks[a];
            let bb = &blocks[b];
            ba.start_min
                .cmp(&bb.start_min)
                .then_with(|| bb.end_min.cmp(&ba.end_min))
                .then_with(|| ba.event_id.cmp(&bb.event_id))
        });

        // Partition into connected overlap clusters.
        let mut cluster: Vec<usize> = Vec::new();
        let mut cluster_end: u16 = 0;

        let flush_cluster = |cluster: &[usize], blocks: &mut [TimeGridBlock]| {
            if cluster.is_empty() {
                return;
            }
            let mut lane_ends: Vec<u16> = Vec::new();
            let mut assigned: Vec<(usize, u8)> = Vec::with_capacity(cluster.len());
            for &idx in cluster {
                let st = blocks[idx].start_min;
                let en = blocks[idx].end_min.max(st.saturating_add(15));
                let lane = lane_ends
                    .iter()
                    .position(|&end| end <= st)
                    .unwrap_or_else(|| {
                        lane_ends.push(0);
                        lane_ends.len() - 1
                    });
                lane_ends[lane] = en;
                assigned.push((idx, lane.min(u8::MAX as usize) as u8));
            }
            let total = lane_ends.len().clamp(1, u8::MAX as usize) as u8;
            for (idx, lane) in assigned {
                blocks[idx].lane = lane;
                blocks[idx].lane_count = total;
            }
        };

        for idx in indices {
            let st = blocks[idx].start_min;
            let en = blocks[idx].end_min.max(st.saturating_add(15));
            if cluster.is_empty() || st < cluster_end {
                cluster.push(idx);
                cluster_end = cluster_end.max(en);
            } else {
                flush_cluster(&cluster, blocks);
                cluster.clear();
                cluster.push(idx);
                cluster_end = en;
            }
        }
        flush_cluster(&cluster, blocks);
    }
}

/// Computes suggested open slots and overlap warnings for `TimeTracksModel` from checked busy
/// intervals, strictly preserving *unknown ≠ free* semantics.
pub fn compute_availability_suggestions(
    tracks: &[AvailabilityTrack],
    window_start_min: u16,
    window_end_min: u16,
    duration_mins: u16,
    selected_start_min: u16,
) -> (Vec<SuggestedTimeSlot>, Vec<String>, String) {
    let dur = duration_mins.clamp(15, 480);
    let win_start = window_start_min.min(1425);
    let win_end = window_end_min.max(win_start.saturating_add(15)).min(1440);
    let sel_end = selected_start_min.saturating_add(dur).min(1440);

    let known_tracks_count = tracks
        .iter()
        .filter(|t| t.coverage == TrackCoverage::Checked || !t.busy.is_empty())
        .count();
    let unknown_names: Vec<&str> = tracks
        .iter()
        .filter(|t| t.coverage != TrackCoverage::Checked)
        .map(|t| t.label.as_str())
        .collect();
    let all_checked = !tracks.is_empty() && unknown_names.is_empty();

    // Overlap warnings for the currently selected [selected_start_min, sel_end) interval.
    // Include KNOWN busy periods even when a track has partial coverage/error (`TrackCoverage::Error`)
    // so a partially-failing owner track never hides known conflicts!
    let mut warnings = Vec::new();
    for track in tracks {
        if track.coverage != TrackCoverage::Checked && track.busy.is_empty() {
            continue;
        }
        for b in &track.busy {
            if b.start_min < sel_end && b.end_min > selected_start_min {
                let ev_name = if b.title.is_empty() || b.is_private {
                    "Busy".to_string()
                } else {
                    b.title.clone()
                };
                warnings.push(format!(
                    "{}: {} ({}–{})",
                    track.label,
                    ev_name,
                    format_hm(b.start_min),
                    format_hm(b.end_min)
                ));
            }
        }
    }

    // Merge busy intervals across all checked AND partial-error tracks with known busy blocks.
    let mut merged: Vec<(u16, u16)> = Vec::new();
    if known_tracks_count > 0 {
        let mut raw: Vec<(u16, u16)> = Vec::new();
        for track in tracks {
            if track.coverage != TrackCoverage::Checked && track.busy.is_empty() {
                continue;
            }
            for b in &track.busy {
                let s = b.start_min.max(win_start);
                let e = b.end_min.min(win_end);
                if e > s {
                    raw.push((s, e));
                }
            }
        }
        raw.sort_unstable();
        for (s, e) in raw {
            if let Some(last) = merged.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
                continue;
            }
            merged.push((s, e));
        }
    }

    // Subtract merged busy intervals from [win_start, win_end] to find 15-min snapped openings.
    let mut suggestions = Vec::new();
    if known_tracks_count > 0 {
        let mut free_gaps = Vec::new();
        let mut cursor = win_start;
        for (bs, be) in merged {
            if bs > cursor {
                free_gaps.push((cursor, bs));
            }
            cursor = cursor.max(be);
        }
        if cursor < win_end {
            free_gaps.push((cursor, win_end));
        }

        for (gs, ge) in free_gaps {
            // Snap gap start up to 15-minute boundary.
            let mut slot_start = gs.div_ceil(15) * 15;
            while slot_start.saturating_add(dur) <= ge && suggestions.len() < 8 {
                let slot_end = slot_start + dur;
                suggestions.push(SuggestedTimeSlot {
                    start_min: slot_start,
                    end_min: slot_end,
                    label: format!("{} – {}", format_hm(slot_start), format_hm(slot_end)),
                    all_checked,
                    is_selected: slot_start == selected_start_min,
                });
                slot_start = slot_start.saturating_add(dur.max(30));
            }
        }
    }

    let summary = if known_tracks_count == 0 {
        "No calendars could be checked".into()
    } else if all_checked {
        if suggestions.is_empty() {
            "All checked · no shared opening in window".into()
        } else {
            "Works for everyone".into()
        }
    } else {
        let who = unknown_names.join(", ");
        if suggestions.is_empty() {
            format!("Partial coverage · no opening for checked; check with {who}")
        } else {
            format!("Works for checked calendars; check with {who}")
        }
    };

    (suggestions, warnings, summary)
}

/// Extracts a safe `https://` video-call URL and human provider name from explicit conference
/// data, location, or description text (Google Meet, Zoom, Microsoft Teams, Jitsi, Webex, Whereby).
pub fn extract_video_call(
    conference_url: Option<&str>,
    conference_label: Option<&str>,
    location: &str,
    description: &str,
) -> Option<(String, String)> {
    if let Some(raw) = conference_url.and_then(clean_https_url) {
        let provider = conference_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| classify_video_provider(&raw).map(ToString::to_string))
            .unwrap_or_else(|| "Video Call".into());
        return Some((raw, provider));
    }
    for haystack in [location, description] {
        for candidate in scan_https_urls(haystack) {
            if let Some(provider) = classify_video_provider(&candidate) {
                return Some((candidate, provider.to_string()));
            }
        }
    }
    None
}

fn clean_https_url(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(['<', '>', '"', '\'', '(', ')', '[', ']'])
        .trim_end_matches(['.', ',', ';', '!', ')']);
    if trimmed.len() <= 8 || !trimmed.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
        return None;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let after_scheme = trimmed.get(8..)?;
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    // Reject userinfo (`user@host`, `meet.google.com:443@evil.com`) and backslashes in authority!
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return None;
    }
    Some(trimmed.to_string())
}

fn scan_https_urls(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest
        .find("https://")
        .or_else(|| rest.find("HTTPS://"))
    {
        let slice = &rest[pos..];
        let end = slice
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '\\')
            })
            .unwrap_or(slice.len());
        let raw = &slice[..end];
        if let Some(clean) = clean_https_url(raw) {
            out.push(clean);
        }
        rest = &slice[end..];
    }
    out
}

pub fn classify_video_provider(url: &str) -> Option<&'static str> {
    let after_scheme = url.get(8..)?;
    let host_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..host_end];
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return None;
    }
    let host = if let Some((h, port)) = authority.split_once(':') {
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        h.to_ascii_lowercase()
    } else {
        authority.to_ascii_lowercase()
    };
    let path = after_scheme[host_end..].to_ascii_lowercase();

    if host == "meet.google.com" && path.len() > 1 {
        return Some("Google Meet");
    }
    if (host == "zoom.us" || host.ends_with(".zoom.us"))
        && (path.starts_with("/j/") || path.starts_with("/my/") || path.starts_with("/w/"))
    {
        return Some("Zoom");
    }
    if (host == "teams.microsoft.com" && path.starts_with("/l/meetup-join/"))
        || (host == "teams.live.com" && path.starts_with("/meet/"))
    {
        return Some("Microsoft Teams");
    }
    if host == "meet.jit.si" && path.len() > 1 {
        return Some("Jitsi");
    }
    if host.ends_with(".webex.com") && path.len() > 1 {
        return Some("Webex");
    }
    if host == "whereby.com" && path.len() > 1 {
        return Some("Whereby");
    }
    None
}

// =============================================================================
// Deterministic Demo Calendar Fixture (for `--headless`, unit tests & demo mode)
// =============================================================================

pub fn demo_calendar_hydration() -> CalendarHydration {
    let sources = vec![
        CalendarSourceRecord {
            id: "src:work".into(),
            account_id: "gm:andrey@stelaxis.com".into(),
            account_email: "andrey@stelaxis.com".into(),
            remote_id: "primary".into(),
            title: "Work".into(),
            time_zone: "Europe/Berlin".into(),
            access_role: CalendarAccessRole::Owner,
            is_primary: true,
            supports_meet: true,
            visible: true,
            last_synced_label: "just now".into(),
            last_error: None,
        },
        CalendarSourceRecord {
            id: "src:personal".into(),
            account_id: "gm:andrey@gmail.com".into(),
            account_email: "andrey@gmail.com".into(),
            remote_id: "primary".into(),
            title: "Personal".into(),
            time_zone: "Europe/Berlin".into(),
            access_role: CalendarAccessRole::Owner,
            is_primary: true,
            supports_meet: true,
            visible: true,
            last_synced_label: "just now".into(),
            last_error: None,
        },
        CalendarSourceRecord {
            id: "src:team".into(),
            account_id: "gm:andrey@stelaxis.com".into(),
            account_email: "andrey@stelaxis.com".into(),
            remote_id: "team@stelaxis.com".into(),
            title: "Team Milestones".into(),
            time_zone: "Europe/Berlin".into(),
            access_role: CalendarAccessRole::Reader,
            is_primary: false,
            supports_meet: false,
            visible: true,
            last_synced_label: "just now".into(),
            last_error: None,
        },
    ];

    let events = vec![
        CalendarEventRecord {
            id: "ev:standup".into(),
            source_id: "src:work".into(),
            account_id: "gm:andrey@stelaxis.com".into(),
            account_email: "andrey@stelaxis.com".into(),
            calendar_title: "Work".into(),
            remote_id: "g-standup-1".into(),
            ical_uid: "standup@stelaxis.com".into(),
            recurring_event_id: Some("g-standup-master".into()),
            title: "Core Engineering Sync".into(),
            start_ms: 1_796_632_200_000, // 2026-12-07 09:30 CET
            end_ms: 1_796_634_000_000,
            start_date: "2026-12-07".into(),
            end_date: "2026-12-07".into(),
            start_min: 9 * 60 + 30,
            end_min: 10 * 60,
            all_day: false,
            event_tz: "Europe/Berlin".into(),
            event_start_iso: "2026-12-07T09:30".into(),
            event_end_iso: "2026-12-07T10:00".into(),
            time_label: "09:30 – 10:00".into(),
            when_label: "Mon, Dec 7 · 09:30 – 10:00 (Europe/Berlin)".into(),
            location: "Google Meet".into(),
            description_plain: "Weekly settlement and edge review.\nhttps://meet.google.com/abc-defg-hij".into(),
            description_doc: Some(RichDoc::plain_text(
                "Weekly settlement and edge review.\nhttps://meet.google.com/abc-defg-hij",
            )),
            organizer_email: "andrey@stelaxis.com".into(),
            organizer_name: "Andrey Rudenko".into(),
            attendees: vec![
                CalendarAttendee {
                    email: "andrey@stelaxis.com".into(),
                    display_name: "Andrey Rudenko".into(),
                    response: RsvpStatus::Accepted,
                    optional: false,
                    organizer: true,
                    is_self: true,
                    resource: false,
                },
                CalendarAttendee {
                    email: "alex@stelaxis.com".into(),
                    display_name: "Alex".into(),
                    response: RsvpStatus::Accepted,
                    optional: false,
                    organizer: false,
                    is_self: false,
                    resource: false,
                },
                CalendarAttendee {
                    email: "ivan@stelaxis.com".into(),
                    display_name: "Ivan".into(),
                    response: RsvpStatus::Tentative,
                    optional: true,
                    organizer: false,
                    is_self: false,
                    resource: false,
                },
            ],
            self_response: RsvpStatus::Accepted,
            status: "confirmed".into(),
            event_type: "default".into(),
            visibility: "default".into(),
            transparent: false,
            recurrence_summary: "Weekly on Monday".into(),
            recurrence_rules: vec!["RRULE:FREQ=WEEKLY;BYDAY=MO".into()],
            reminders_summary: "popup:10".into(),
            video_url: Some("https://meet.google.com/abc-defg-hij".into()),
            video_provider: Some("Google Meet".into()),
            html_link: Some("https://calendar.google.com/event?eid=standup".into()),
            etag: "\"etag-standup-1\"".into(),
            is_primary_calendar: true,
            can_edit: true,
            can_rsvp: true,
            can_delete: true,
            is_organizer: true,
            guests_can_modify: false,
            guests_can_invite: true,
            guests_can_see_other_guests: true,
            has_pending_op: false,
            pending_op_error: None,
        },
        CalendarEventRecord {
            id: "ev:partner-call".into(),
            source_id: "src:work".into(),
            account_id: "gm:andrey@stelaxis.com".into(),
            account_email: "andrey@stelaxis.com".into(),
            calendar_title: "Work".into(),
            remote_id: "g-partner-1".into(),
            ical_uid: "partner@external.io".into(),
            recurring_event_id: None,
            title: "Liquidity Partner Review".into(),
            start_ms: 1_796_635_800_000, // 2026-12-07 10:30 CET
            end_ms: 1_796_639_400_000,
            start_date: "2026-12-07".into(),
            end_date: "2026-12-07".into(),
            start_min: 10 * 60 + 30,
            end_min: 11 * 60 + 30,
            all_day: false,
            event_tz: "Europe/Berlin".into(),
            event_start_iso: "2026-12-07T10:30".into(),
            event_end_iso: "2026-12-07T11:30".into(),
            time_label: "10:30 – 11:30".into(),
            when_label: "Mon, Dec 7 · 10:30 – 11:30 (Europe/Berlin)".into(),
            location: "https://us02web.zoom.us/j/89123456789".into(),
            description_plain: "Q1 liquidity onboarding & FIX testing walkthrough.".into(),
            description_doc: Some(RichDoc::plain_text(
                "Q1 liquidity onboarding & FIX testing walkthrough.",
            )),
            organizer_email: "elena@partner.io".into(),
            organizer_name: "Elena K.".into(),
            attendees: vec![
                CalendarAttendee {
                    email: "elena@partner.io".into(),
                    display_name: "Elena K.".into(),
                    response: RsvpStatus::Accepted,
                    optional: false,
                    organizer: true,
                    is_self: false,
                    resource: false,
                },
                CalendarAttendee {
                    email: "andrey@stelaxis.com".into(),
                    display_name: "Andrey Rudenko".into(),
                    response: RsvpStatus::NeedsAction,
                    optional: false,
                    organizer: false,
                    is_self: true,
                    resource: false,
                },
            ],
            self_response: RsvpStatus::NeedsAction,
            status: "confirmed".into(),
            event_type: "default".into(),
            visibility: "default".into(),
            transparent: false,
            recurrence_summary: String::new(),
            recurrence_rules: Vec::new(),
            reminders_summary: "default".into(),
            video_url: Some("https://us02web.zoom.us/j/89123456789".into()),
            video_provider: Some("Zoom".into()),
            html_link: Some("https://calendar.google.com/event?eid=partner".into()),
            etag: "\"etag-partner-1\"".into(),
            is_primary_calendar: true,
            can_edit: false,
            can_rsvp: true,
            can_delete: true,
            is_organizer: false,
            guests_can_modify: false,
            guests_can_invite: false,
            guests_can_see_other_guests: true,
            has_pending_op: false,
            pending_op_error: None,
        },
        CalendarEventRecord {
            id: "ev:allday-offsite".into(),
            source_id: "src:team".into(),
            account_id: "gm:andrey@stelaxis.com".into(),
            account_email: "andrey@stelaxis.com".into(),
            calendar_title: "Team Milestones".into(),
            remote_id: "g-offsite-1".into(),
            ical_uid: "offsite@stelaxis.com".into(),
            recurring_event_id: None,
            title: "v2 Launch Freeze".into(),
            start_ms: 1_796_684_400_000, // 2026-12-08
            end_ms: 1_796_857_200_000,   // 2026-12-10 exclusive
            start_date: "2026-12-08".into(),
            end_date: "2026-12-10".into(),
            start_min: 0,
            end_min: 1440,
            all_day: true,
            event_tz: "Europe/Berlin".into(),
            event_start_iso: "2026-12-08".into(),
            event_end_iso: "2026-12-10".into(),
            time_label: "All day".into(),
            when_label: "Tue, Dec 8 – Wed, Dec 9 · All day".into(),
            location: "Berlin".into(),
            description_plain: "Release stabilization window across desktop & Fold 8.".into(),
            description_doc: Some(RichDoc::plain_text(
                "Release stabilization window across desktop & Fold 8.",
            )),
            organizer_email: "team@stelaxis.com".into(),
            organizer_name: "Team".into(),
            attendees: Vec::new(),
            self_response: RsvpStatus::None,
            status: "confirmed".into(),
            event_type: "default".into(),
            visibility: "default".into(),
            transparent: true,
            recurrence_summary: String::new(),
            recurrence_rules: Vec::new(),
            reminders_summary: String::new(),
            video_url: None,
            video_provider: None,
            html_link: Some("https://calendar.google.com/event?eid=offsite".into()),
            etag: "\"etag-offsite-1\"".into(),
            is_primary_calendar: false,
            can_edit: false,
            can_rsvp: false,
            can_delete: false,
            is_organizer: false,
            guests_can_modify: false,
            guests_can_invite: false,
            guests_can_see_other_guests: true,
            has_pending_op: false,
            pending_op_error: None,
        },
        CalendarEventRecord {
            id: "ev:workout".into(),
            source_id: "src:personal".into(),
            account_id: "gm:andrey@gmail.com".into(),
            account_email: "andrey@gmail.com".into(),
            calendar_title: "Personal".into(),
            remote_id: "g-workout-1".into(),
            ical_uid: "workout@gmail.com".into(),
            recurring_event_id: None,
            title: "Kettlebell + Pull-ups".into(),
            start_ms: 1_796_749_200_000, // 2026-12-08 18:00 CET
            end_ms: 1_796_752_800_000,
            start_date: "2026-12-08".into(),
            end_date: "2026-12-08".into(),
            start_min: 18 * 60,
            end_min: 19 * 60,
            all_day: false,
            event_tz: "Europe/Berlin".into(),
            event_start_iso: "2026-12-08T18:00".into(),
            event_end_iso: "2026-12-08T19:00".into(),
            time_label: "18:00 – 19:00".into(),
            when_label: "Tue, Dec 8 · 18:00 – 19:00 (Europe/Berlin)".into(),
            location: "Home".into(),
            description_plain: "Strength session.".into(),
            description_doc: Some(RichDoc::plain_text("Strength session.")),
            organizer_email: "andrey@gmail.com".into(),
            organizer_name: "Andrey".into(),
            attendees: Vec::new(),
            self_response: RsvpStatus::None,
            status: "confirmed".into(),
            event_type: "default".into(),
            visibility: "private".into(),
            transparent: false,
            recurrence_summary: String::new(),
            recurrence_rules: Vec::new(),
            reminders_summary: "popup:15".into(),
            video_url: None,
            video_provider: None,
            html_link: Some("https://calendar.google.com/event?eid=workout".into()),
            etag: "\"etag-workout-1\"".into(),
            is_primary_calendar: true,
            can_edit: true,
            can_rsvp: false,
            can_delete: true,
            is_organizer: true,
            guests_can_modify: false,
            guests_can_invite: true,
            guests_can_see_other_guests: true,
            has_pending_op: false,
            pending_op_error: None,
        },
    ];

    CalendarHydration {
        live_mode: false,
        display_zone: "Europe/Berlin".into(),
        today_date: "2026-12-07".into(),
        now_min: 10 * 60 + 15,
        now_ms: 1_796_634_900_000,
        sources,
        events,
        drafts: Vec::new(),
        availabilities: Vec::new(),
        known_locations: vec!["Berlin".into(), "Google Meet".into(), "Home".into()],
        known_guests: vec![
            "alex@stelaxis.com".into(),
            "ivan@stelaxis.com".into(),
            "elena@partner.io".into(),
        ],
        sync: CalendarSyncStatus {
            window_start_date: "2026-09-08".into(),
            window_end_date: "2027-12-07".into(),
            syncing: false,
            last_synced_label: "demo".into(),
            last_error: None,
            pending_ops_count: 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_date_roundtrip_and_monday_week_math() {
        let d = CivilDate::parse("2026-12-07").unwrap();
        assert_eq!(d.weekday_mon0(), 0); // Monday
        assert_eq!(d.weekday_short(), "Mon");
        assert_eq!(d.add_days(6).format(), "2026-12-13");
        assert_eq!(d.add_days(6).weekday_mon0(), 6); // Sunday
        assert!(d.add_days(6).is_weekend());
        assert_eq!(d.add_days(3).monday_of_week(), d);
        assert_eq!(d.add_months(1).format(), "2027-01-07");
        assert_eq!(CivilDate::parse("2024-02-29").unwrap().add_months(12).format(), "2025-02-28");
    }

    #[test]
    fn video_call_extractor_detects_all_major_providers_and_rejects_unsafe_schemes() {
        assert_eq!(
            extract_video_call(None, None, "https://meet.google.com/abc-defg-hij", ""),
            Some(("https://meet.google.com/abc-defg-hij".into(), "Google Meet".into()))
        );
        assert_eq!(
            extract_video_call(None, None, "", "Join Zoom: https://us02web.zoom.us/j/123456789?pwd=xyz."),
            Some(("https://us02web.zoom.us/j/123456789?pwd=xyz".into(), "Zoom".into()))
        );
        assert_eq!(
            extract_video_call(None, None, "", "https://teams.microsoft.com/l/meetup-join/abc123"),
            Some(("https://teams.microsoft.com/l/meetup-join/abc123".into(), "Microsoft Teams".into()))
        );
        assert_eq!(
            extract_video_call(None, None, "https://meet.jit.si/StelaxisDaily", ""),
            Some(("https://meet.jit.si/StelaxisDaily".into(), "Jitsi".into()))
        );
        assert_eq!(
            extract_video_call(Some("javascript:alert(1)"), Some("Evil"), "", ""),
            None
        );
        // Reject userinfo host spoofing!
        assert_eq!(
            extract_video_call(None, None, "https://meet.google.com:443@evil.com/abc", ""),
            None
        );
        assert_eq!(
            extract_video_call(
                Some("https://meet.google.com:443@evil.com/abc"),
                Some("Google Meet"),
                "",
                ""
            ),
            None
        );
        assert_eq!(
            extract_video_call(None, None, "", "https://evilzoom.us/j/123456"),
            None
        );
    }

    #[test]
    fn partial_error_track_still_blocks_known_busy_periods() {
        let tracks = vec![AvailabilityTrack {
            id: "you".into(),
            label: "You".into(),
            detail: "Work ok · Personal failed".into(),
            coverage: TrackCoverage::Error,
            optional: false,
            busy: vec![TrackBusyBlock {
                start_min: 600,
                end_min: 660,
                title: "Known Standup".into(),
                time_label: "10:00 – 11:00".into(),
                location: String::new(),
                calendar_label: "Work".into(),
                is_private: false,
            }],
        }];
        let (slots, warnings, summary) =
            compute_availability_suggestions(&tracks, 600, 720, 30, 615);
        assert!(warnings.iter().any(|w| w.contains("Known Standup")));
        assert!(slots.iter().all(|s| s.start_min >= 660 || s.end_min <= 600));
        assert!(slots.iter().all(|s| !s.all_checked));
        assert!(summary.contains("You"));
    }

    #[test]
    fn from_event_preserves_event_tz_wall_times_and_midnight_end() {
        let mut ev = demo_calendar_hydration().events.remove(0);
        // Display zone is Europe/Berlin (15:00-16:00) while event_tz is America/New_York (09:00-10:00).
        ev.start_date = "2026-06-15".into();
        ev.end_date = "2026-06-15".into();
        ev.start_min = 15 * 60;
        ev.end_min = 16 * 60;
        ev.event_tz = "America/New_York".into();
        ev.event_start_iso = "2026-06-15T09:00".into();
        ev.event_end_iso = "2026-06-15T10:00".into();
        let form = CalendarDraftForm::from_event(&ev);
        assert_eq!(form.start, "2026-06-15T09:00");
        assert_eq!(form.end, "2026-06-15T10:00");
        assert_eq!(form.zone, "America/New_York");

        // Fallback when event_start_iso is empty and end_min == 1440 (24:00 -> next day 00:00, not 23:59).
        ev.event_start_iso.clear();
        ev.event_end_iso.clear();
        ev.end_min = 1440;
        let form2 = CalendarDraftForm::from_event(&ev);
        assert_eq!(form2.end, "2026-06-16T00:00");
    }

    #[test]
    fn rebase_onto_server_preserves_concurrent_server_edits_and_guests() {
        let orig = CalendarDraftForm {
            title: "Design Sync".into(),
            start: "2026-06-15T10:00".into(),
            end: "2026-06-15T11:00".into(),
            zone: "Europe/Berlin".into(),
            guests: "alice@example.com".into(),
            location: "Room A".into(),
            notes: "Initial notes".into(),
            ..CalendarDraftForm::default()
        };
        let mut user = orig.clone();
        user.title = "Design Sync (Renamed)".into();
        user.guests = "alice@example.com, ?carol@example.com".into();
        user.scope = RecurrenceScope::Following;

        let mut server = orig.clone();
        server.start = "2026-06-15T14:00".into();
        server.end = "2026-06-15T15:00".into();
        server.location = "Room B".into();
        server.guests = "alice@example.com, bob@example.com".into();

        let rebased = user.rebase_onto_server(&orig, &server);
        assert_eq!(rebased.title, "Design Sync (Renamed)");
        assert_eq!(rebased.start, "2026-06-15T14:00");
        assert_eq!(rebased.end, "2026-06-15T15:00");
        assert_eq!(rebased.location, "Room B");
        assert_eq!(
            rebased.guests,
            "alice@example.com, bob@example.com, ?carol@example.com"
        );
        assert_eq!(rebased.scope, RecurrenceScope::Following);
    }

    #[test]
    fn overlap_packer_assigns_deterministic_lanes() {
        let mk = |id: &str, s: u16, e: u16| TimeGridBlock {
            event_id: id.into(),
            title: id.into(),
            time_label: String::new(),
            calendar_label: String::new(),
            video_provider: None,
            col: 0,
            start_min: s,
            end_min: e,
            lane: 0,
            lane_count: 1,
            is_selected: false,
            is_primary_cal: true,
            is_transparent: false,
            needs_reply: false,
            declined: false,
            read_only: false,
            can_drag: true,
            is_recurring: false,
            is_draft: false,
        };
        let mut blocks = vec![
            mk("a", 540, 660),
            mk("b", 570, 630),
            mk("c", 630, 690),
            mk("d", 720, 780),
        ];
        pack_day_column_lanes(&mut blocks);
        assert_eq!(blocks[0].lane, 0);
        assert_eq!(blocks[0].lane_count, 2);
        assert_eq!(blocks[1].lane, 1);
        assert_eq!(blocks[1].lane_count, 2);
        assert_eq!(blocks[2].lane, 1);
        assert_eq!(blocks[2].lane_count, 2);
        assert_eq!(blocks[3].lane, 0);
        assert_eq!(blocks[3].lane_count, 1);
    }

    #[test]
    fn availability_suggestions_preserve_unknown_not_free_semantics() {
        let tracks = vec![
            AvailabilityTrack {
                id: "you".into(),
                label: "You".into(),
                detail: "Work".into(),
                coverage: TrackCoverage::Checked,
                optional: false,
                busy: vec![TrackBusyBlock {
                    start_min: 540,
                    end_min: 600,
                    title: "Standup".into(),
                    time_label: "09:00 – 10:00".into(),
                    location: String::new(),
                    calendar_label: "Work".into(),
                    is_private: false,
                }],
            },
            AvailabilityTrack {
                id: "ava@ext.io".into(),
                label: "Ava".into(),
                detail: "notFound".into(),
                coverage: TrackCoverage::Unknown,
                optional: false,
                busy: Vec::new(),
            },
        ];
        let (slots, warnings, summary) =
            compute_availability_suggestions(&tracks, 540, 720, 30, 555);
        assert!(!slots.is_empty());
        assert_eq!(slots[0].start_min, 600);
        assert!(!slots[0].all_checked);
        assert!(summary.contains("check with Ava"));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Standup"));
    }
}
