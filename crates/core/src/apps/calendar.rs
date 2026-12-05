//! Production Calendar application panels:
//! - `calendar.grid` (Default root: Notion Calendar-style 1..=7 day monochrome Time-Grid)
//! - `calendar.agenda` (Date-grouped chronological ListView + Day Agenda)
//! - `calendar.month` (Monday-first 6-week Month Grid)
//! - `calendar.event` (Event details, universal video-call Join, attendees, RSVP, delete scope)
//! - `calendar.draft` (Persistent local draft editor with autocomplete, recurrence, conflict recovery)
//! - `calendar.availability` (Multi-account Google FreeBusy Find a Time tracks)
//! - `calendar.sources` (Connected Google calendars, access roles, visibility & sync status)

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::calendar_model::{
    AvailabilityTrack, CalendarDraftForm, CalendarDraftLifecycle, CalendarDraftRecord,
    CalendarEventRecord, CalendarSourceRecord, CivilDate, MonthDayCell, MonthEventChip,
    MonthGridModel, RecurrenceScope, RsvpStatus, TimeGridAllDayItem, TimeGridBlock, TimeGridDayCol,
    TimeGridModel, TimeTracksModel, TrackCoverage, classify_recurrence_preset,
    compute_availability_suggestions, draft_guest_fingerprint, format_hm, month_long_name,
    pack_day_column_lanes, parse_hm, recurrence_for_preset,
};
use crate::effects::Effect;
use crate::listview::{FilterTagDef, FilterTerm, ListRow, ListState, parse_filter};
use crate::panel::{LocalUndoStack, PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{
    Brick, FormField, InlineStat, MetaEntry, NavTarget, RichDoc, SelectOption, TextKind,
    TextRunBlock, Tone, UiDocument,
};

use super::{
    ActionOutcome, DemoStore, PanelInstance, PanelState, dedup_preserve_order, empty_panel_view,
    sql_escape,
};

static NEXT_LOCAL_CAL_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn allocate_calendar_id(prefix: &str) -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = NEXT_LOCAL_CAL_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{ts}-{seq}")
}

pub const AVAILABILITY_STALE_MS: i64 = 5 * 60 * 1000;

/// Built-in common IANA time zones for instant local autocomplete (zero network needed).
pub const COMMON_TIMEZONES: &[&str] = &[
    "UTC",
    "Europe/Berlin",
    "Europe/London",
    "Europe/Paris",
    "Europe/Zurich",
    "Europe/Amsterdam",
    "Europe/Madrid",
    "Europe/Warsaw",
    "Europe/Moscow",
    "Europe/Istanbul",
    "America/New_York",
    "America/Chicago",
    "America/Denver",
    "America/Los_Angeles",
    "America/Toronto",
    "America/Sao_Paulo",
    "Asia/Dubai",
    "Asia/Singapore",
    "Asia/Tokyo",
    "Asia/Hong_Kong",
    "Asia/Seoul",
    "Asia/Kolkata",
    "Australia/Sydney",
    "Pacific/Auckland",
];

pub const REMINDER_PRESETS: &[&str] = &[
    "default",
    "popup:10",
    "popup:15",
    "popup:30",
    "popup:10,email:60",
    "popup:60",
    "popup:1440",
];

pub const RECURRENCE_PRESETS: &[&str] = &[
    "RRULE:FREQ=DAILY",
    "RRULE:FREQ=WEEKLY",
    "RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR",
    "RRULE:FREQ=WEEKLY;INTERVAL=2",
    "RRULE:FREQ=MONTHLY",
    "RRULE:FREQ=YEARLY",
];

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    let today = current_today_date(store);
    match key.kind.as_str() {
        "calendar.grid" => {
            let mut anchor = today;
            let mut explicit_days = None;
            let mut filter_text = String::new();
            for part in key.arg.split('|') {
                if let Some(d) = part.strip_prefix("day:")
                    && let Some(parsed) = CivilDate::parse(d)
                {
                    anchor = parsed;
                } else if let Some(n) = part.strip_prefix("days:")
                    && let Ok(days) = n.parse::<u8>()
                {
                    explicit_days = Some(days.clamp(1, 7));
                } else if let Some(f) = part.strip_prefix("filter:") {
                    filter_text = f.to_string();
                } else if let Some(parsed) = CivilDate::parse(part) {
                    anchor = parsed;
                }
            }
            (
                PanelWidth::new(8),
                PanelState::CalendarGrid {
                    anchor_date: anchor.format(),
                    explicit_days,
                    selected_event_id: None,
                    filter_text,
                    filter_focused: false,
                    all_day_expanded: false,
                },
            )
        }
        "calendar.agenda" => {
            let mut day_scope = None;
            let mut initial_filter = String::new();
            for part in key.arg.split('|') {
                if let Some(d) = part.strip_prefix("day:")
                    && CivilDate::parse(d).is_some()
                {
                    day_scope = Some(d.to_string());
                } else if let Some(f) = part.strip_prefix("filter:") {
                    initial_filter = f.to_string();
                }
            }
            let mut list = ListState::new(
                "calendar_agenda",
                "Filter (@calendar: @account: @with: @date: @video @invited @all_day)",
            );
            if !initial_filter.is_empty() {
                list.set_filter(initial_filter);
            }
            (
                PanelWidth::new(5),
                PanelState::CalendarAgenda { day_scope, list },
            )
        }
        "calendar.month" => {
            let mut year = today.year;
            let mut month = today.month;
            let mut filter_text = String::new();
            for part in key.arg.split('|') {
                if let Some(f) = part.strip_prefix("filter:") {
                    filter_text = f.to_string();
                } else if let Some((y_s, m_s)) = part.split_once('-')
                    && let (Ok(y), Ok(m)) = (y_s.parse::<i32>(), m_s.parse::<u32>())
                    && (1..=12).contains(&m)
                {
                    year = y;
                    month = m;
                }
            }
            (
                PanelWidth::new(7),
                PanelState::CalendarMonth {
                    year,
                    month,
                    selected_date: today.format(),
                    selected_event_id: None,
                    filter_text,
                    filter_focused: false,
                },
            )
        }
        "calendar.event" => (
            PanelWidth::new(5),
            PanelState::CalendarEvent {
                event_id: key.arg.clone(),
                confirm_delete: false,
                delete_scope: RecurrenceScope::This,
                delete_notify: true,
            },
        ),
        "calendar.draft" => {
            let draft = build_initial_calendar_draft(&key.arg, store);
            let notes = draft.form.notes.clone();
            (
                PanelWidth::new(5),
                PanelState::CalendarDraft {
                    draft: Box::new(draft),
                    notes: LocalUndoStack::new(notes),
                    dirty: false,
                    validation_error: None,
                    restore_state: super::DraftRestoreState::Ready,
                },
            )
        }
        "calendar.availability" => {
            let draft_id = key
                .arg
                .strip_prefix("draft:")
                .unwrap_or(&key.arg)
                .to_string();
            let draft = store.calendar.drafts.iter().find(|d| d.id == draft_id);
            let date = draft
                .and_then(|d| CivilDate::parse(&d.form.start))
                .unwrap_or(today)
                .format();
            let zone = draft
                .map(|d| d.form.zone.clone())
                .filter(|z| !z.is_empty())
                .unwrap_or_else(|| store.calendar.display_zone.clone());
            let duration_mins = draft
                .and_then(|d| estimate_draft_duration_mins(&d.form))
                .unwrap_or(30)
                .clamp(15, 480);
            let selected_start_min = draft
                .and_then(|d| extract_time_mins(&d.form.start))
                .map(|m| ((m / 15) * 15).clamp(540, 1020 - duration_mins.min(480)))
                .unwrap_or(540);
            (
                PanelWidth::new(6),
                PanelState::CalendarAvailability {
                    draft_id,
                    request_id: None,
                    date,
                    window_start_min: 9 * 60,
                    window_end_min: 17 * 60,
                    duration_mins,
                    zone,
                    selected_start_min,
                },
            )
        }
        _ => (
            PanelWidth::new(5),
            PanelState::CalendarSources {
                list: ListState::new("calendar_sources", "Filter calendars..."),
            },
        ),
    }
}

pub(super) fn panel_title(state: &PanelState, store: &DemoStore) -> String {
    match state {
        PanelState::CalendarGrid { anchor_date, .. } => {
            if let Some(d) = CivilDate::parse(anchor_date) {
                format!("{} {}", d.month_short(), d.year)
            } else {
                "calendar".into()
            }
        }
        PanelState::CalendarAgenda { day_scope, .. } => match day_scope {
            Some(day) => CivilDate::parse(day)
                .map(|d| format!("{} {} {}", d.weekday_short(), d.month_short(), d.day))
                .unwrap_or_else(|| day.clone()),
            None => "agenda".into(),
        },
        PanelState::CalendarMonth { year, month, .. } => {
            format!("{} {}", month_long_name(*month).to_lowercase(), year)
        }
        PanelState::CalendarEvent { event_id, .. } => store
            .calendar
            .events
            .iter()
            .find(|e| e.id == *event_id)
            .map(|e| {
                if e.title.trim().is_empty() {
                    "(untitled event)".into()
                } else {
                    e.title.clone()
                }
            })
            .unwrap_or_else(|| "event".into()),
        PanelState::CalendarDraft {
            draft,
            restore_state,
            ..
        } => match restore_state {
            super::DraftRestoreState::Loading => "loading draft".into(),
            super::DraftRestoreState::Missing => "draft unavailable".into(),
            super::DraftRestoreState::Ready => {
                if !draft.form.title.trim().is_empty() {
                    draft.form.title.clone()
                } else if draft.event_id.is_some() {
                    "edit event".into()
                } else {
                    "new event".into()
                }
            }
        },
        PanelState::CalendarAvailability { date, .. } => format!("find a time · {date}"),
        PanelState::CalendarSources { .. } => "calendars".into(),
        _ => "calendar".into(),
    }
}

fn current_today_date(store: &DemoStore) -> CivilDate {
    CivilDate::parse(&store.calendar.today_date).unwrap_or(CivilDate {
        year: 2026,
        month: 12,
        day: 7,
    })
}

fn extract_time_mins(iso: &str) -> Option<u16> {
    let time_part = iso.split('T').nth(1)?;
    let hm = time_part.get(..5)?;
    parse_hm(hm)
}

fn estimate_draft_duration_mins(form: &CalendarDraftForm) -> Option<u16> {
    if form.all_day {
        return Some(60);
    }
    let s = extract_time_mins(&form.start)?;
    let e = extract_time_mins(&form.end)?;
    if e > s {
        Some((e - s).clamp(15, 480))
    } else {
        Some(30)
    }
}

pub(crate) fn build_initial_calendar_draft(arg: &str, store: &DemoStore) -> CalendarDraftRecord {
    if let Some(did) = arg.strip_prefix("draft:")
        && let Some(existing) = store.calendar.drafts.iter().find(|d| d.id == did)
    {
        return existing.clone();
    }
    if let Some(eid) = arg.strip_prefix("edit:")
        && let Some(ev) = store.calendar.events.iter().find(|e| e.id == eid)
    {
        if let Some(existing) = store
            .calendar
            .drafts
            .iter()
            .find(|d| d.event_id.as_deref() == Some(eid))
        {
            return existing.clone();
        }
        let form = CalendarDraftForm::from_event(ev);
        return CalendarDraftRecord {
            id: allocate_calendar_id("cdraft"),
            event_id: Some(ev.id.clone()),
            revision: 1,
            initial_form: Some(Box::new(form.clone())),
            form,
            initial_notes: ev.description_plain.clone(),
            client_event_id: None,
            base_etag: ev.etag.clone(),
            conflict_remote_etag: None,
            pending_zone_conversion: false,
            lifecycle: CalendarDraftLifecycle::Draft,
            last_error: None,
            last_op_id: None,
            can_retry_op: false,
            is_recurring_event: ev.is_recurring(),
            meet_status_label: ev.video_url.clone(),
            updated_at_ms: store.calendar.now_ms,
        };
    }
    if let Some(eid) = arg.strip_prefix("dup:")
        && let Some(ev) = store.calendar.events.iter().find(|e| e.id == eid)
    {
        let mut form = CalendarDraftForm::from_event(ev);
        if !store
            .calendar
            .sources
            .iter()
            .any(|s| s.id == form.source_id && s.writable())
            && let Some(def) = store.calendar.default_writable_source()
        {
            form.source_id = def.id.clone();
        }
        return CalendarDraftRecord {
            id: allocate_calendar_id("cdraft"),
            event_id: None,
            revision: 1,
            form,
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
            updated_at_ms: store.calendar.now_ms,
        };
    }

    let today = current_today_date(store);
    let default_src = store.calendar.default_writable_source();
    let mut source_id = default_src.map(|s| s.id.clone()).unwrap_or_default();
    let mut zone = default_src
        .map(|s| s.time_zone.clone())
        .filter(|z| !z.is_empty())
        .unwrap_or_else(|| {
            if store.calendar.display_zone.is_empty() {
                "UTC".into()
            } else {
                store.calendar.display_zone.clone()
            }
        });
    let supports_meet = default_src.is_some_and(|s| s.supports_meet);

    let next_half_hour = ((store.calendar.now_min as u32).div_ceil(30) * 30).min(23 * 60) as u16;
    let mut start_date = today.format();
    let mut start_min = next_half_hour;
    let mut end_date = today.format();
    let mut end_min = (next_half_hour + 60).min(23 * 60 + 45);

    if let Some(rest) = arg.strip_prefix("new:") {
        let parts: Vec<&str> = rest.split('|').collect();
        for p in parts {
            if let Some(sid) = p.strip_prefix("source:") {
                source_id = sid.to_string();
            } else if let Some(z) = p.strip_prefix("zone:") {
                if !z.trim().is_empty() {
                    zone = z.trim().to_string();
                }
            } else if let Some(st) = p.strip_prefix("start:") {
                if let Some((d, hm)) = st.split_once('T') {
                    start_date = d.to_string();
                    if let Some(m) = parse_hm(hm) {
                        start_min = m;
                    }
                } else if CivilDate::parse(st).is_some() {
                    start_date = st.to_string();
                }
            } else if let Some(en) = p.strip_prefix("end:") {
                if let Some((d, hm)) = en.split_once('T') {
                    end_date = d.to_string();
                    if let Some(m) = parse_hm(hm) {
                        end_min = m;
                    }
                } else if CivilDate::parse(en).is_some() {
                    end_date = en.to_string();
                }
            } else if CivilDate::parse(p).is_some() {
                start_date = p.to_string();
                end_date = p.to_string();
            }
        }
        if end_date == start_date && end_min <= start_min {
            end_min = (start_min + 30).min(23 * 60 + 45);
        }
    }

    CalendarDraftRecord {
        id: allocate_calendar_id("cdraft"),
        event_id: None,
        revision: 1,
        form: CalendarDraftForm {
            source_id,
            start: format!("{start_date}T{}", format_hm(start_min)),
            end: format!("{end_date}T{}", format_hm(end_min)),
            zone,
            meet: supports_meet,
            ..CalendarDraftForm::default()
        },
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
        updated_at_ms: store.calendar.now_ms,
    }
}

// =============================================================================
// Shared Calendar Filter Grammar (`@calendar:` `@source:` `@account:` `@with:` `@date:` `@after:` `@before:` `@meet` `@video` `@invited` `@all_day`)
// =============================================================================

pub fn calendar_filter_tags(store: &DemoStore) -> Vec<FilterTagDef> {
    let cal_names = dedup_preserve_order(store.calendar.sources.iter().map(|s| s.title.clone()));
    let acct_emails = dedup_preserve_order(
        store
            .calendar
            .sources
            .iter()
            .map(|s| s.account_email.clone()),
    );
    vec![
        FilterTagDef::valued("calendar", "Filter by calendar name", cal_names),
        FilterTagDef::valued("source", "Filter by calendar source ID", Vec::new()),
        FilterTagDef::valued("account", "Filter by Google account email", acct_emails),
        FilterTagDef::valued("with", "Filter by guest or organizer", store.calendar.known_guests.clone()),
        FilterTagDef::valued("date", "Events overlapping YYYY-MM-DD", Vec::new()),
        FilterTagDef::valued("after", "Events ending after Unix timestamp (s)", Vec::new()),
        FilterTagDef::valued("before", "Events starting before Unix timestamp (s)", Vec::new()),
        FilterTagDef::boolean("video", "Events with a video call link (Meet/Zoom/Teams/Jitsi)"),
        FilterTagDef::boolean("meet", "Events with a Google Meet link"),
        FilterTagDef::boolean("invited", "Invitations awaiting your RSVP"),
        FilterTagDef::boolean("all_day", "All-day events"),
    ]
}

fn event_matches_filter(
    ev: &CalendarEventRecord,
    filter_text: &str,
    tag_defs: &[FilterTagDef],
    sources_by_id: &HashMap<&str, &CalendarSourceRecord>,
    fts_hits: Option<&HashSet<String>>,
) -> (bool, Vec<String>) {
    let trimmed = filter_text.trim();
    if trimmed.is_empty() {
        let visible = sources_by_id
            .get(ev.source_id.as_str())
            .is_none_or(|s| s.visible);
        return (visible, Vec::new());
    }

    let parsed = parse_filter(trimmed, tag_defs, false);
    let mut errors = parsed.errors;
    let mut text_terms = Vec::new();
    let mut has_explicit_source_filter = false;

    for term in &parsed.terms {
        match term {
            FilterTerm::Text(t) => text_terms.push(t.as_str()),
            FilterTerm::BoolTag { name, negated } => {
                let matched = match name.as_str() {
                    "video" => ev.video_url.is_some(),
                    "meet" => ev.video_provider.as_deref() == Some("Google Meet"),
                    "invited" => ev.needs_reply(),
                    "all_day" => ev.all_day,
                    _ => true,
                };
                if if *negated { matched } else { !matched } {
                    return (false, errors);
                }
            }
            FilterTerm::FieldTag {
                name,
                needle,
                negated,
            } => {
                let matched = match name.as_str() {
                    "calendar" => {
                        has_explicit_source_filter = true;
                        ev.calendar_title.to_ascii_lowercase().contains(needle)
                    }
                    "source" => {
                        has_explicit_source_filter = true;
                        ev.source_id.eq_ignore_ascii_case(needle)
                    }
                    "account" => {
                        has_explicit_source_filter = true;
                        ev.account_email.to_ascii_lowercase().contains(needle)
                    }
                    "with" => {
                        ev.organizer_email.to_ascii_lowercase().contains(needle)
                            || ev.organizer_name.to_ascii_lowercase().contains(needle)
                            || ev.attendees.iter().any(|a| {
                                a.email.to_ascii_lowercase().contains(needle)
                                    || a.display_name.to_ascii_lowercase().contains(needle)
                            })
                    }
                    "date" => {
                        CivilDate::parse(needle).is_some_and(|d| ev.overlaps_date(&d.format()))
                    }
                    "after" => match needle.parse::<i64>() {
                        Ok(secs) => ev.end_ms >= secs.saturating_mul(1000),
                        Err(_) => {
                            errors.push(format!("@after expects Unix seconds, got '{needle}'"));
                            true
                        }
                    },
                    "before" => match needle.parse::<i64>() {
                        Ok(secs) => ev.start_ms <= secs.saturating_mul(1000),
                        Err(_) => {
                            errors.push(format!("@before expects Unix seconds, got '{needle}'"));
                            true
                        }
                    },
                    _ => true,
                };
                if if *negated { matched } else { !matched } {
                    return (false, errors);
                }
            }
            FilterTerm::DateTag { .. } | FilterTerm::NumericTag { .. } => {}
        }
    }

    if !has_explicit_source_filter
        && sources_by_id
            .get(ev.source_id.as_str())
            .is_some_and(|s| !s.visible)
    {
        return (false, errors);
    }

    if !text_terms.is_empty() {
        if let Some(hits) = fts_hits {
            if !hits.contains(&ev.id) {
                return (false, errors);
            }
        } else {
            let blob = format!(
                "{} {} {} {} {} {} {}",
                ev.title,
                ev.location,
                ev.description_plain,
                ev.organizer_name,
                ev.organizer_email,
                ev.calendar_title,
                ev.attendees
                    .iter()
                    .map(|a| format!("{} {}", a.display_name, a.email))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
            .to_ascii_lowercase();
            for term in text_terms {
                if !blob.contains(term) {
                    return (false, errors);
                }
            }
        }
    }

    (true, errors)
}

pub fn filtered_events<'a>(
    store: &'a DemoStore,
    filter_text: &str,
) -> (Vec<&'a CalendarEventRecord>, Vec<String>) {
    let tag_defs = calendar_filter_tags(store);
    let sources_by_id: HashMap<&str, &CalendarSourceRecord> = store
        .calendar
        .sources
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();
    let fts_hits = store.calendar_fts_matches.as_ref();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for ev in &store.calendar.events {
        let (ok, errs) = event_matches_filter(ev, filter_text, &tag_defs, &sources_by_id, fts_hits);
        if errors.is_empty() && !errs.is_empty() {
            errors = errs;
        }
        if ok {
            out.push(ev);
        }
    }
    out.sort_by(|a, b| {
        a.start_ms
            .cmp(&b.start_ms)
            .then_with(|| b.all_day.cmp(&a.all_day))
            .then_with(|| a.id.cmp(&b.id))
    });
    (out, errors)
}

// =============================================================================
// List Sources (`calendar.agenda` and `calendar.sources`)
// =============================================================================

pub fn agenda_list_source(
    day_scope: Option<&str>,
    filter_text: &str,
    store: &DemoStore,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let today = current_today_date(store);
    let today_str = today.format();
    let multi_account = store
        .calendar
        .sources
        .iter()
        .map(|s| s.account_id.as_str())
        .collect::<HashSet<_>>()
        .len()
        > 1;

    let (events, _) = filtered_events(store, filter_text);
    let mut rows = Vec::new();

    for ev in events {
        if let Some(day) = day_scope {
            if !ev.overlaps_date(day) {
                continue;
            }
        } else if filter_text.trim().is_empty() {
            // Upcoming timeline starts at "now" (includes in-progress events and today's all-day events).
            let ended_before_now = if ev.all_day {
                ev.end_date <= today_str
            } else {
                ev.end_ms < store.calendar.now_ms
            };
            if ended_before_now {
                continue;
            }
        }

        let section_date_str = day_scope.unwrap_or(ev.start_date.as_str());
        let section_label = CivilDate::parse(section_date_str)
            .map(|d| d.section_label(Some(today)))
            .unwrap_or_else(|| section_date_str.to_string());

        let mut sub_parts = vec![ev.time_label.clone()];
        if let Some(ref vp) = ev.video_provider {
            sub_parts.push(vp.clone());
        } else if !ev.location.trim().is_empty() {
            sub_parts.push(ev.location.clone());
        }
        if ev.is_recurring() {
            sub_parts.push("repeats".into());
        }

        let meta = if multi_account {
            format!("{} · {}", ev.calendar_title, ev.account_email)
        } else {
            ev.calendar_title.clone()
        };

        let mut row = ListRow::new(
            ev.id.clone(),
            if ev.title.trim().is_empty() {
                "(untitled event)"
            } else {
                ev.title.as_str()
            },
        )
        .subtitle(sub_parts.join(" · "))
        .meta(meta)
        .unread(ev.needs_reply())
        .section_header(section_label)
        .target(NavTarget::new("calendar.event", &ev.id, &ev.title))
        .server_matched(true)
        .server_ordered(true);

        if ev.has_pending_op {
            row = row.badge("pending", Tone::Strong);
        } else if ev.needs_reply() {
            row = row.badge("reply", Tone::Signal);
        } else if ev.is_declined() {
            row = row.badge("declined", Tone::Neutral);
        }
        rows.push(row);
    }

    (rows, calendar_filter_tags(store))
}

pub fn sources_list_source(store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let acct_emails = dedup_preserve_order(
        store
            .calendar
            .sources
            .iter()
            .map(|s| s.account_email.clone()),
    );
    let tags = vec![
        FilterTagDef::valued("account", "Filter by Google account", acct_emails),
        FilterTagDef::boolean("writable", "Writable calendars"),
        FilterTagDef::boolean("visible", "Visible calendars"),
    ];
    let mut rows = Vec::new();
    for s in &store.calendar.sources {
        let role_label = s.access_role.as_str();
        let meet_part = if s.supports_meet { " · Meet" } else { "" };
        let err_part = s
            .last_error
            .as_deref()
            .map(|e| format!(" · Error: {e}"))
            .unwrap_or_default();
        let row = ListRow::new(s.id.clone(), s.title.clone())
            .subtitle(format!(
                "{} · {} · {}{meet_part}{err_part}",
                s.account_email, role_label, s.time_zone
            ))
            .meta(if s.last_synced_label.is_empty() {
                "—".into()
            } else {
                s.last_synced_label.clone()
            })
            .checked(s.visible)
            .badge(
                if s.writable() { "write" } else { "read-only" },
                if s.last_error.is_some() {
                    Tone::Alert
                } else {
                    Tone::Neutral
                },
            )
            .with_field_tag("account", &s.account_email)
            .with_bool_tag("writable", s.writable())
            .with_bool_tag("visible", s.visible);
        rows.push(row);
    }
    (rows, tags)
}

// =============================================================================
// Spatial Brick Projectors (`TimeGrid`, `MonthGrid`, `TimeTracks`)
// =============================================================================

pub fn resolved_grid_day_count(
    explicit_days: Option<u8>,
    panel_width_units: u8,
    mobile_compact_slots: bool,
) -> u8 {
    if let Some(n) = explicit_days {
        return n.clamp(1, 7);
    }
    if mobile_compact_slots {
        if panel_width_units >= 8 {
            5
        } else if panel_width_units >= 5 {
            3
        } else {
            1
        }
    } else if panel_width_units >= 7 {
        7
    } else if panel_width_units >= 5 {
        3
    } else {
        1
    }
}

pub fn grid_visible_start_date(anchor: CivilDate, day_count: u8) -> CivilDate {
    if day_count == 7 {
        anchor.monday_of_week()
    } else {
        anchor
    }
}

pub fn build_time_grid_model(
    anchor_date: &str,
    day_count: u8,
    selected_event_id: Option<&str>,
    filter_text: &str,
    filter_focused: bool,
    all_day_expanded: bool,
    store: &DemoStore,
) -> (TimeGridModel, Vec<String>) {
    let today = current_today_date(store);
    let anchor = CivilDate::parse(anchor_date).unwrap_or(today);
    let start_day = grid_visible_start_date(anchor, day_count);

    let mut days = Vec::with_capacity(day_count as usize);
    let mut day_strs = Vec::with_capacity(day_count as usize);
    let mut now_col = None;

    for i in 0..day_count {
        let d = start_day.add_days(i as i64);
        let d_str = d.format();
        if d == today {
            now_col = Some(i);
        }
        days.push(TimeGridDayCol {
            date: d_str.clone(),
            weekday_short: d.weekday_short().to_string(),
            day_num: d.day.to_string(),
            is_today: d == today,
            is_weekend: d.is_weekend(),
            is_selected: d == anchor,
        });
        day_strs.push(d_str);
    }

    let first_day_str = day_strs.first().cloned().unwrap_or_default();
    let last_day_str = day_strs.last().cloned().unwrap_or_default();
    let (events, filter_errors) = filtered_events(store, filter_text);
    let multi_cal = store.calendar.sources.len() > 1;

    let mut raw_all_day = Vec::new();
    let mut blocks = Vec::new();
    let mut ordered_event_ids = Vec::new();

    for ev in events {
        if ev.all_day {
            if ev.end_date <= first_day_str || ev.start_date > last_day_str {
                continue;
            }
            let start_col = day_strs
                .iter()
                .position(|d| d.as_str() >= ev.start_date.as_str())
                .unwrap_or(0) as u8;
            let end_col_excl = day_strs
                .iter()
                .position(|d| d.as_str() >= ev.end_date.as_str())
                .unwrap_or(day_strs.len()) as u8;
            let span_cols = end_col_excl.saturating_sub(start_col).max(1);
            ordered_event_ids.push(ev.id.clone());
            raw_all_day.push((ev, start_col, span_cols));
            continue;
        }

        if ev.end_date < first_day_str || ev.start_date > last_day_str {
            continue;
        }
        let mut pushed_id = false;
        for (col_idx, col_date) in day_strs.iter().enumerate() {
            if !ev.overlaps_date(col_date) {
                continue;
            }
            let s_min = if *col_date == ev.start_date {
                ev.start_min
            } else {
                0
            };
            let e_min = if *col_date == ev.end_date {
                ev.end_min.max(s_min.saturating_add(15))
            } else {
                1440
            };
            if e_min <= s_min {
                continue;
            }
            if !pushed_id {
                ordered_event_ids.push(ev.id.clone());
                pushed_id = true;
            }
            blocks.push(TimeGridBlock {
                event_id: ev.id.clone(),
                title: if ev.title.trim().is_empty() {
                    "(untitled event)".into()
                } else {
                    ev.title.clone()
                },
                time_label: ev.time_label.clone(),
                calendar_label: if multi_cal {
                    ev.calendar_title.clone()
                } else {
                    String::new()
                },
                video_provider: ev.video_provider.clone(),
                col: col_idx as u8,
                start_min: s_min,
                end_min: e_min.min(1440),
                lane: 0,
                lane_count: 1,
                is_selected: selected_event_id == Some(ev.id.as_str()),
                is_primary_cal: ev.is_primary_calendar,
                is_transparent: ev.transparent,
                needs_reply: ev.needs_reply(),
                declined: ev.is_declined(),
                read_only: !ev.can_edit,
                can_drag: ev.can_edit && !ev.is_special_event_type(),
                is_recurring: ev.is_recurring(),
                is_draft: false,
            });
        }
    }

    // Overlay active unsaved / saving Calendar Drafts directly on the Time-Grid so releasing a
    // drag-create (or editing time/title in an open Draft panel) stays visibly anchored on the grid!
    for draft in &store.calendar.drafts {
        if draft.lifecycle == CalendarDraftLifecycle::Saved {
            continue;
        }
        // For edit drafts, only draw a separate draft overlay if the user changed time or title,
        // so opening an event to inspect doesn't double-render the exact same block.
        if let Some(ref eid) = draft.event_id
            && let Some(orig_form) = draft.initial_form.as_deref()
            && draft.form.start == orig_form.start
            && draft.form.end == orig_form.end
            && draft.form.title == orig_form.title
            && draft.lifecycle == CalendarDraftLifecycle::Draft
        {
            let _ = eid;
            continue;
        }
        if draft.form.all_day {
            continue;
        }
        let Some((s_date, s_t)) = draft.form.start.split_once('T') else {
            continue;
        };
        let Some((e_date, e_t)) = draft.form.end.split_once('T') else {
            continue;
        };
        let (Some(s_m), Some(e_m_raw)) = (parse_hm(s_t), parse_hm(e_t)) else {
            continue;
        };
        if e_date < first_day_str.as_str() || s_date > last_day_str.as_str() {
            continue;
        }
        let status_tag = if draft.pending_zone_conversion {
            "converting…"
        } else {
            match draft.lifecycle {
                CalendarDraftLifecycle::Saving => "saving…",
                CalendarDraftLifecycle::Conflict => "conflict",
                CalendarDraftLifecycle::Failed => "error",
                _ => "draft",
            }
        };
        let draft_title = if draft.form.title.trim().is_empty() {
            "New Event".to_string()
        } else {
            draft.form.title.clone()
        };
        for (col_idx, col_date) in day_strs.iter().enumerate() {
            // Skip end_date if the draft ends exactly at 00:00 on that day.
            if col_date.as_str() < s_date || col_date.as_str() > e_date {
                continue;
            }
            if col_date.as_str() == e_date && col_date.as_str() > s_date && e_m_raw == 0 {
                continue;
            }
            let col_s = if col_date.as_str() == s_date { s_m } else { 0 };
            let col_e = if col_date.as_str() == e_date {
                e_m_raw.max(col_s.saturating_add(15))
            } else {
                1440
            };
            if col_e <= col_s {
                continue;
            }
            blocks.push(TimeGridBlock {
                event_id: format!("draft:{}", draft.id),
                title: draft_title.clone(),
                time_label: format!("{} – {} · {status_tag}", format_hm(col_s), format_hm(col_e)),
                calendar_label: String::new(),
                video_provider: None,
                col: col_idx as u8,
                start_min: col_s,
                end_min: col_e.min(1440),
                lane: 0,
                lane_count: 1,
                is_selected: false,
                is_primary_cal: true,
                is_transparent: false,
                needs_reply: false,
                declined: false,
                read_only: draft.is_locked(),
                can_drag: false,
                is_recurring: draft.is_recurring_event,
                is_draft: true,
            });
        }
    }

    pack_day_column_lanes(&mut blocks);

    // Pack all-day spans into compact rows (cap at 3 unless expanded).
    let mut row_occupied: Vec<Vec<bool>> = Vec::new();
    let mut all_day_items = Vec::new();
    let mut all_day_overflow = 0u16;
    let max_visible_rows: usize = if all_day_expanded { 16 } else { 3 };

    for (ev, start_col, span_cols) in raw_all_day {
        let s = start_col as usize;
        let e = (s + span_cols as usize).min(day_count as usize);
        let mut chosen_row = None;
        for (r_idx, occ) in row_occupied.iter_mut().enumerate() {
            if occ[s..e].iter().all(|&b| !b) {
                for cell in &mut occ[s..e] {
                    *cell = true;
                }
                chosen_row = Some(r_idx);
                break;
            }
        }
        let row_idx = chosen_row.unwrap_or_else(|| {
            let mut occ = vec![false; day_count as usize];
            for cell in &mut occ[s..e] {
                *cell = true;
            }
            row_occupied.push(occ);
            row_occupied.len() - 1
        });
        if row_idx < max_visible_rows {
            all_day_items.push(TimeGridAllDayItem {
                event_id: ev.id.clone(),
                title: if ev.title.trim().is_empty() {
                    "(untitled event)".into()
                } else {
                    ev.title.clone()
                },
                calendar_label: if multi_cal {
                    ev.calendar_title.clone()
                } else {
                    String::new()
                },
                start_col,
                span_cols,
                row_slot: row_idx as u8,
                is_selected: selected_event_id == Some(ev.id.as_str()),
                needs_reply: ev.needs_reply(),
                declined: ev.is_declined(),
                read_only: !ev.can_edit,
            });
        } else {
            all_day_overflow = all_day_overflow.saturating_add(1);
        }
    }

    let status_line = build_sync_status_line(store);
    let model = TimeGridModel {
        days,
        all_day_items,
        all_day_overflow,
        all_day_expanded,
        blocks,
        now_col,
        now_min: now_col.map(|_| store.calendar.now_min),
        display_zone: store.calendar.display_zone.clone(),
        filter_text: filter_text.to_string(),
        filter_focused,
        filter_errors,
        day_count_label: match day_count {
            1 => "1d".into(),
            7 => "Week".into(),
            n => format!("{n}d"),
        },
        status_line,
        loading: store.calendar.sync.syncing,
    };

    (model, ordered_event_ids)
}

pub fn build_month_grid_model(
    year: i32,
    month: u32,
    selected_date: &str,
    selected_event_id: Option<&str>,
    filter_text: &str,
    filter_focused: bool,
    store: &DemoStore,
) -> MonthGridModel {
    let today = current_today_date(store);
    let first_of_month = CivilDate {
        year,
        month,
        day: 1,
    };
    let grid_start = first_of_month.monday_of_week();
    let (events, filter_errors) = filtered_events(store, filter_text);

    let mut cells = Vec::with_capacity(42);
    for offset in 0..42i64 {
        let d = grid_start.add_days(offset);
        let d_str = d.format();
        let mut day_chips = Vec::new();
        let mut total_for_day = 0u16;
        for ev in &events {
            if !ev.overlaps_date(&d_str) {
                continue;
            }
            total_for_day = total_for_day.saturating_add(1);
            if day_chips.len() < 3 {
                day_chips.push(MonthEventChip {
                    event_id: ev.id.clone(),
                    title: if ev.title.trim().is_empty() {
                        "(untitled)".into()
                    } else {
                        ev.title.clone()
                    },
                    time_prefix: if ev.all_day {
                        String::new()
                    } else {
                        format_hm(ev.start_min)
                    },
                    is_selected: selected_event_id == Some(ev.id.as_str()),
                    is_primary_cal: ev.is_primary_calendar,
                    needs_reply: ev.needs_reply(),
                    declined: ev.is_declined(),
                });
            }
        }
        let overflow_count = total_for_day.saturating_sub(day_chips.len() as u16);
        cells.push(MonthDayCell {
            date: d_str.clone(),
            day_num: d.day as u8,
            in_month: d.year == year && d.month == month,
            is_today: d == today,
            is_weekend: d.is_weekend(),
            is_selected: d_str == selected_date,
            events: day_chips,
            overflow_count,
        });
    }

    MonthGridModel {
        year,
        month,
        month_label: format!("{} {}", month_long_name(month), year),
        cells,
        filter_text: filter_text.to_string(),
        filter_focused,
        filter_errors,
        status_line: build_sync_status_line(store),
        loading: store.calendar.sync.syncing,
    }
}

pub fn build_sync_status_line(store: &DemoStore) -> String {
    if store.calendar.sync.syncing {
        return "Syncing Google Calendar…".into();
    }
    if let Some(ref err) = store.calendar.sync.last_error {
        return format!("Sync error: {err}");
    }
    if store.calendar.sources.is_empty() {
        return "No Google Calendar enabled".into();
    }
    let pending = if store.calendar.sync.pending_ops_count > 0 {
        format!(" · {} pending", store.calendar.sync.pending_ops_count)
    } else {
        String::new()
    };
    format!(
        "{} · {}{pending}",
        store.calendar.display_zone, store.calendar.sync.last_synced_label
    )
}

// =============================================================================
// Panel Actions
// =============================================================================

pub(super) fn run_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
    effective_width_units: u8,
) -> ActionOutcome {
    let today = current_today_date(store);

    match &mut panel.state {
        PanelState::CalendarGrid {
            anchor_date,
            explicit_days,
            selected_event_id,
            filter_text,
            filter_focused,
            all_day_expanded,
        } => {
            let day_count = resolved_grid_day_count(*explicit_days, effective_width_units, false);
            let anchor = CivilDate::parse(anchor_date).unwrap_or(today);
            match action_id {
                "cal.prev" => {
                    let step = if day_count == 7 { 7 } else { day_count as i64 };
                    let next = anchor.add_days(-step);
                    *anchor_date = next.format();
                    maybe_ensure_range(next, day_count, store)
                }
                "cal.next" => {
                    let step = if day_count == 7 { 7 } else { day_count as i64 };
                    let next = anchor.add_days(step);
                    *anchor_date = next.format();
                    maybe_ensure_range(next, day_count, store)
                }
                "cal.today" => {
                    *anchor_date = today.format();
                    ActionOutcome::none()
                }
                "cal.filter" => {
                    *filter_focused = !*filter_focused;
                    ActionOutcome::none()
                }
                "cal.toggle_all_day" => {
                    *all_day_expanded = !*all_day_expanded;
                    ActionOutcome::none()
                }
                "cal.new_event" => ActionOutcome::open_child(
                    NavTarget::new("calendar.draft", format!("new:{anchor_date}"), "New Event"),
                    false,
                ),
                "cal.view_agenda" | "cal.cycle_view" => {
                    let arg = if filter_text.trim().is_empty() {
                        "upcoming".into()
                    } else {
                        format!("filter:{}", filter_text.trim())
                    };
                    panel.key = PanelKey::new("calendar.agenda", arg);
                    panel.max_width = PanelWidth::new(5);
                    let mut list = ListState::new(
                        "calendar_agenda",
                        "Filter (@calendar: @account: @with: @date: @video @invited @all_day)",
                    );
                    if !filter_text.trim().is_empty() {
                        list.set_filter(filter_text.clone());
                    }
                    panel.state = PanelState::CalendarAgenda {
                        day_scope: None,
                        list,
                    };
                    ActionOutcome::none()
                }
                "cal.view_month" => {
                    let y = anchor.year;
                    let m = anchor.month;
                    let f = filter_text.clone();
                    let arg = if f.trim().is_empty() {
                        format!("{y:04}-{m:02}")
                    } else {
                        format!("{y:04}-{m:02}|filter:{}", f.trim())
                    };
                    panel.key = PanelKey::new("calendar.month", arg);
                    panel.max_width = PanelWidth::new(7);
                    panel.state = PanelState::CalendarMonth {
                        year: y,
                        month: m,
                        selected_date: anchor.format(),
                        selected_event_id: selected_event_id.clone(),
                        filter_text: f,
                        filter_focused: false,
                    };
                    maybe_ensure_month_range(y, m, store)
                }
                "cal.days_1" | "cal.days_2" | "cal.days_3" | "cal.days_4" | "cal.days_5"
                | "cal.days_6" | "cal.days_7" => {
                    let n = action_id
                        .strip_prefix("cal.days_")
                        .and_then(|s| s.parse::<u8>().ok())
                        .unwrap_or(7)
                        .clamp(1, 7);
                    *explicit_days = Some(n);
                    maybe_ensure_range(anchor, n, store)
                }
                "cal.sources" => ActionOutcome::open_child(
                    NavTarget::new("calendar.sources", "all", "Calendars"),
                    false,
                ),
                "cal.sync" => ActionOutcome::none().with_effect(Effect::CalendarSync {
                    account_id: None,
                }),
                "cal.accounts" => ActionOutcome::open_child(
                    NavTarget::new("accounts.list", "all", "Accounts"),
                    false,
                ),
                _ => ActionOutcome::none(),
            }
        }
        PanelState::CalendarAgenda { day_scope, list } => {
            let filter_text = list.filter_text.clone();
            let focus_date = day_scope
                .as_deref()
                .and_then(CivilDate::parse)
                .unwrap_or(today);
            match action_id {
                "cal.new_event" => ActionOutcome::open_child(
                    NavTarget::new(
                        "calendar.draft",
                        format!("new:{}", focus_date.format()),
                        "New Event",
                    ),
                    false,
                ),
                "cal.today" => {
                    *day_scope = None;
                    list.clear_filter();
                    ActionOutcome::none()
                }
                "cal.cycle_view" | "cal.view_month" => {
                    let y = focus_date.year;
                    let m = focus_date.month;
                    let arg = if filter_text.trim().is_empty() {
                        format!("{y:04}-{m:02}")
                    } else {
                        format!("{y:04}-{m:02}|filter:{}", filter_text.trim())
                    };
                    panel.key = PanelKey::new("calendar.month", arg);
                    panel.max_width = PanelWidth::new(7);
                    panel.state = PanelState::CalendarMonth {
                        year: y,
                        month: m,
                        selected_date: focus_date.format(),
                        selected_event_id: None,
                        filter_text,
                        filter_focused: false,
                    };
                    maybe_ensure_month_range(y, m, store)
                }
                "cal.view_grid" | "cal.days_1" | "cal.days_2" | "cal.days_3" | "cal.days_4"
                | "cal.days_5" | "cal.days_6" | "cal.days_7" => {
                    let explicit_days = action_id
                        .strip_prefix("cal.days_")
                        .and_then(|s| s.parse::<u8>().ok())
                        .map(|n| n.clamp(1, 7));
                    let arg = if filter_text.trim().is_empty() {
                        format!("day:{}", focus_date.format())
                    } else {
                        format!("day:{}|filter:{}", focus_date.format(), filter_text.trim())
                    };
                    panel.key = PanelKey::new("calendar.grid", arg);
                    panel.max_width = PanelWidth::new(8);
                    panel.state = PanelState::CalendarGrid {
                        anchor_date: focus_date.format(),
                        explicit_days,
                        selected_event_id: None,
                        filter_text,
                        filter_focused: false,
                        all_day_expanded: false,
                    };
                    maybe_ensure_range(focus_date, explicit_days.unwrap_or(7), store)
                }
                "cal.sources" => ActionOutcome::open_child(
                    NavTarget::new("calendar.sources", "all", "Calendars"),
                    false,
                ),
                "cal.sync" => ActionOutcome::none().with_effect(Effect::CalendarSync {
                    account_id: None,
                }),
                "cal.accounts" => ActionOutcome::open_child(
                    NavTarget::new("accounts.list", "all", "Accounts"),
                    false,
                ),
                _ => ActionOutcome::none(),
            }
        }
        PanelState::CalendarMonth {
            year,
            month,
            selected_date,
            selected_event_id,
            filter_text,
            filter_focused,
        } => {
            let cur = CivilDate {
                year: *year,
                month: *month,
                day: 1,
            };
            match action_id {
                "cal.prev" => {
                    let prev = cur.add_months(-1);
                    *year = prev.year;
                    *month = prev.month;
                    *selected_date = prev.format();
                    maybe_ensure_month_range(*year, *month, store)
                }
                "cal.next" => {
                    let next = cur.add_months(1);
                    *year = next.year;
                    *month = next.month;
                    *selected_date = next.format();
                    maybe_ensure_month_range(*year, *month, store)
                }
                "cal.today" => {
                    *year = today.year;
                    *month = today.month;
                    *selected_date = today.format();
                    ActionOutcome::none()
                }
                "cal.filter" => {
                    *filter_focused = !*filter_focused;
                    ActionOutcome::none()
                }
                "cal.open_day" => {
                    let arg = if filter_text.trim().is_empty() {
                        format!("day:{selected_date}")
                    } else {
                        format!("day:{selected_date}|filter:{}", filter_text.trim())
                    };
                    ActionOutcome::open_child(
                        NavTarget::new("calendar.agenda", arg, selected_date.clone()),
                        false,
                    )
                }
                "cal.new_event" => ActionOutcome::open_child(
                    NavTarget::new(
                        "calendar.draft",
                        format!("new:{selected_date}"),
                        "New Event",
                    ),
                    false,
                ),
                "cal.cycle_view" | "cal.view_grid" | "cal.days_1" | "cal.days_2"
                | "cal.days_3" | "cal.days_4" | "cal.days_5" | "cal.days_6" | "cal.days_7" => {
                    let explicit_days = action_id
                        .strip_prefix("cal.days_")
                        .and_then(|s| s.parse::<u8>().ok())
                        .map(|n| n.clamp(1, 7));
                    let anchor_date = CivilDate::parse(selected_date).unwrap_or(today);
                    let anchor = selected_date.clone();
                    let f = filter_text.clone();
                    let sel = selected_event_id.clone();
                    panel.key = PanelKey::new("calendar.grid", format!("day:{anchor}"));
                    panel.max_width = PanelWidth::new(8);
                    panel.state = PanelState::CalendarGrid {
                        anchor_date: anchor,
                        explicit_days,
                        selected_event_id: sel,
                        filter_text: f,
                        filter_focused: false,
                        all_day_expanded: false,
                    };
                    maybe_ensure_range(anchor_date, explicit_days.unwrap_or(7), store)
                }
                "cal.view_agenda" => {
                    let f = filter_text.clone();
                    panel.key = PanelKey::new("calendar.agenda", "upcoming");
                    panel.max_width = PanelWidth::new(5);
                    let mut list = ListState::new(
                        "calendar_agenda",
                        "Filter (@calendar: @account: @with: @date: @video @invited @all_day)",
                    );
                    if !f.trim().is_empty() {
                        list.set_filter(f);
                    }
                    panel.state = PanelState::CalendarAgenda {
                        day_scope: None,
                        list,
                    };
                    ActionOutcome::none()
                }
                "cal.sources" => ActionOutcome::open_child(
                    NavTarget::new("calendar.sources", "all", "Calendars"),
                    false,
                ),
                "cal.sync" => ActionOutcome::none().with_effect(Effect::CalendarSync {
                    account_id: None,
                }),
                "cal.accounts" => ActionOutcome::open_child(
                    NavTarget::new("accounts.list", "all", "Accounts"),
                    false,
                ),
                _ => ActionOutcome::none(),
            }
        }
        PanelState::CalendarEvent {
            event_id,
            confirm_delete,
            delete_scope,
            delete_notify,
        } => {
            let Some(ev) = store
                .calendar
                .events
                .iter()
                .find(|e| e.id == *event_id)
                .cloned()
            else {
                return ActionOutcome::none();
            };
            match action_id {
                "event.join_call" => {
                    if let Some(url) = ev.video_url {
                        ActionOutcome::none().with_effect(Effect::OpenUrl { url })
                    } else {
                        ActionOutcome::none()
                    }
                }
                "event.rsvp_yes" | "event.rsvp_maybe" | "event.rsvp_no" => {
                    if !ev.can_rsvp {
                        return ActionOutcome::none();
                    }
                    let resp = match action_id {
                        "event.rsvp_yes" => RsvpStatus::Accepted,
                        "event.rsvp_maybe" => RsvpStatus::Tentative,
                        _ => RsvpStatus::Declined,
                    };
                    if let Some(mut_ev) = store.calendar.events.iter_mut().find(|e| e.id == ev.id) {
                        mut_ev.self_response = resp;
                        for att in &mut mut_ev.attendees {
                            if att.is_self {
                                att.response = resp;
                            }
                        }
                        if store.calendar.live_mode {
                            mut_ev.has_pending_op = true;
                        }
                    }
                    ActionOutcome::item_mutated(ev.id.clone()).with_effect(
                        Effect::CalendarRespond {
                            event_id: ev.id,
                            response: resp,
                        },
                    )
                }
                "event.edit" => {
                    if !ev.can_edit {
                        return ActionOutcome::none();
                    }
                    ActionOutcome::open_child(
                        NavTarget::new("calendar.draft", format!("edit:{}", ev.id), "Edit Event"),
                        false,
                    )
                }
                "event.duplicate" => ActionOutcome::open_child(
                    NavTarget::new(
                        "calendar.draft",
                        format!("dup:{}", ev.id),
                        "Duplicate Event",
                    ),
                    false,
                ),
                "event.open_google" => {
                    if let Some(url) = ev.html_link {
                        ActionOutcome::none().with_effect(Effect::OpenUrl { url })
                    } else {
                        ActionOutcome::none()
                    }
                }
                "event.delete_prompt" => {
                    if !ev.can_delete {
                        return ActionOutcome::none();
                    }
                    *confirm_delete = !*confirm_delete;
                    ActionOutcome::none()
                }
                "event.delete_cancel" => {
                    *confirm_delete = false;
                    ActionOutcome::none()
                }
                "event.delete_confirm" => {
                    if !ev.can_delete {
                        return ActionOutcome::none();
                    }
                    *confirm_delete = false;
                    let scope = if ev.is_recurring() {
                        *delete_scope
                    } else {
                        RecurrenceScope::This
                    };
                    let notify = *delete_notify;
                    if !store.calendar.live_mode {
                        store.calendar.events.retain(|e| e.id != ev.id);
                    } else if let Some(mut_ev) =
                        store.calendar.events.iter_mut().find(|e| e.id == ev.id)
                    {
                        mut_ev.has_pending_op = true;
                    }
                    ActionOutcome::item_removed(ev.id.clone()).with_effect(
                        Effect::CalendarDeleteEvent {
                            event_id: ev.id,
                            etag: ev.etag,
                            scope,
                            notify,
                        },
                    )
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::CalendarDraft {
            draft,
            notes,
            dirty,
            validation_error,
            restore_state,
        } => {
            match *restore_state {
                super::DraftRestoreState::Loading => return ActionOutcome::none(),
                super::DraftRestoreState::Missing => {
                    return if action_id == "cal_draft.close_missing" {
                        ActionOutcome::close_self()
                    } else {
                        ActionOutcome::none()
                    };
                }
                super::DraftRestoreState::Ready => {}
            }
            draft.form.notes = notes.current().clone();
            match action_id {
                "cal_draft.save" => {
                    if draft.is_locked() {
                        return ActionOutcome::none();
                    }
                    if draft.lifecycle == CalendarDraftLifecycle::Conflict {
                        *validation_error = Some(
                            "Event changed on server — click Review Latest, Reload Server, or Rebase & Edit before saving.".into(),
                        );
                        return ActionOutcome::none();
                    }
                    if let Err(err) = validate_draft_form_basic(&draft.form, store) {
                        *validation_error = Some(err);
                        return ActionOutcome::none();
                    }
                    *validation_error = None;
                    if *dirty {
                        draft.revision = draft.revision.saturating_add(1);
                        *dirty = false;
                    }
                    draft.updated_at_ms = store.calendar.now_ms;

                    if !store.calendar.live_mode {
                        apply_demo_draft_commit(store, draft);
                        draft.lifecycle = CalendarDraftLifecycle::Saved;
                        store.calendar.drafts.retain(|d| d.id != draft.id);
                        return ActionOutcome::none().with_effect(Effect::CalendarCommitDraft {
                            draft_id: draft.id.clone(),
                            revision: draft.revision,
                        });
                    }

                    draft.lifecycle = CalendarDraftLifecycle::Saving;
                    draft.last_error = None;
                    upsert_store_draft(store, draft);
                    let mut out = ActionOutcome::none();
                    out.emitted.push(Effect::CalendarSaveDraft {
                        draft: Box::new((**draft).clone()),
                    });
                    out.emitted.push(Effect::CalendarCommitDraft {
                        draft_id: draft.id.clone(),
                        revision: draft.revision,
                    });
                    out
                }
                "cal_draft.find_time" => {
                    if draft.is_locked() {
                        return ActionOutcome::none();
                    }
                    if *dirty {
                        draft.revision = draft.revision.saturating_add(1);
                        *dirty = false;
                    }
                    draft.updated_at_ms = store.calendar.now_ms;
                    upsert_store_draft(store, draft);
                    let mut out = ActionOutcome::open_child(
                        NavTarget::new(
                            "calendar.availability",
                            format!("draft:{}", draft.id),
                            "Find a Time",
                        ),
                        false,
                    );
                    if store.calendar.live_mode {
                        out.emitted.push(Effect::CalendarSaveDraft {
                            draft: Box::new((**draft).clone()),
                        });
                    }
                    out
                }
                "cal_draft.discard" => {
                    let did = draft.id.clone();
                    store.calendar.drafts.retain(|d| d.id != did);
                    ActionOutcome::close_self()
                        .with_effect(Effect::CalendarDiscardDraft { draft_id: did })
                }
                "cal_draft.review_latest" => {
                    if let Some(eid) = draft.event_id.clone() {
                        ActionOutcome::open_child(
                            NavTarget::new("calendar.event", eid, "Latest Event"),
                            false,
                        )
                    } else {
                        ActionOutcome::none()
                    }
                }
                "cal_draft.retry" => {
                    if draft.lifecycle == CalendarDraftLifecycle::Conflict {
                        return ActionOutcome::none();
                    }
                    if let Some(op_id) = draft.last_op_id.clone() {
                        draft.lifecycle = CalendarDraftLifecycle::Saving;
                        draft.last_error = None;
                        ActionOutcome::none().with_effect(Effect::CalendarRetryOp { op_id })
                    } else {
                        ActionOutcome::none()
                    }
                }
                "cal_draft.reload_latest" => {
                    if let Some(eid) = draft.event_id.as_deref()
                        && let Some(ev) = store.calendar.events.iter().find(|e| e.id == eid).cloned()
                    {
                        let fresh_form = CalendarDraftForm::from_event(&ev);
                        draft.form = fresh_form.clone();
                        draft.initial_form = Some(Box::new(fresh_form));
                        draft.initial_notes = ev.description_plain.clone();
                        notes.commit(draft.form.notes.clone());
                        draft.base_etag = ev.etag.clone();
                        draft.conflict_remote_etag = None;
                        draft.last_error = None;
                        draft.lifecycle = CalendarDraftLifecycle::Draft;
                        draft.revision = draft.revision.saturating_add(1);
                        draft.updated_at_ms = store.calendar.now_ms;
                        *dirty = false;
                        *validation_error = None;
                        upsert_store_draft(store, draft);
                        let mut out = ActionOutcome::none();
                        if store.calendar.live_mode {
                            out.emitted.push(Effect::CalendarSaveDraft {
                                draft: Box::new((**draft).clone()),
                            });
                            out.emitted.push(Effect::CalendarDismissDraftError {
                                draft_id: draft.id.clone(),
                            });
                        }
                        out
                    } else {
                        ActionOutcome::none()
                    }
                }
                "cal_draft.dismiss_error" => {
                    let was_conflict = draft.lifecycle == CalendarDraftLifecycle::Conflict;
                    if was_conflict {
                        // 3-way rebase onto the latest server version so untouched fields,
                        // concurrent server edits, and other attendees' RSVPs are preserved!
                        let latest_ev = draft.event_id.as_deref().and_then(|eid| {
                            store
                                .calendar
                                .events
                                .iter()
                                .find(|e| e.id == eid)
                                .cloned()
                        });
                        if let Some(ref ev) = latest_ev {
                            let server_form = CalendarDraftForm::from_event(ev);
                            if let Some(orig_form) = draft.initial_form.as_deref() {
                                draft.form = draft.form.rebase_onto_server(orig_form, &server_form);
                                notes.commit(draft.form.notes.clone());
                            }
                            draft.initial_form = Some(Box::new(server_form));
                            draft.initial_notes = ev.description_plain.clone();
                        }
                        let latest_etag = latest_ev
                            .as_ref()
                            .map(|e| e.etag.clone())
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                draft
                                    .conflict_remote_etag
                                    .clone()
                                    .filter(|s| !s.is_empty())
                            });
                        if let Some(etag) = latest_etag
                            && !etag.is_empty()
                        {
                            draft.base_etag = etag;
                        }
                        draft.conflict_remote_etag = None;
                        draft.revision = draft.revision.saturating_add(1);
                        draft.updated_at_ms = store.calendar.now_ms;
                        *dirty = false;
                    }
                    draft.last_error = None;
                    if matches!(
                        draft.lifecycle,
                        CalendarDraftLifecycle::Conflict | CalendarDraftLifecycle::Failed
                    ) {
                        draft.lifecycle = CalendarDraftLifecycle::Draft;
                    }
                    *validation_error = None;
                    upsert_store_draft(store, draft);
                    let mut out = ActionOutcome::none();
                    if was_conflict && store.calendar.live_mode {
                        out.emitted.push(Effect::CalendarSaveDraft {
                            draft: Box::new((**draft).clone()),
                        });
                    }
                    out.emitted.push(Effect::CalendarDismissDraftError {
                        draft_id: draft.id.clone(),
                    });
                    out
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::CalendarAvailability {
            draft_id,
            request_id,
            date,
            window_start_min,
            window_end_min,
            duration_mins,
            zone,
            selected_start_min,
        } => {
            let cur_date = CivilDate::parse(date).unwrap_or(today);
            match action_id {
                "avail.prev_day" => {
                    *date = cur_date.add_days(-1).format();
                    ActionOutcome::none()
                }
                "avail.next_day" => {
                    *date = cur_date.add_days(1).format();
                    ActionOutcome::none()
                }
                "avail.check" => {
                    let Some(draft) = store
                        .calendar
                        .drafts
                        .iter()
                        .find(|d| d.id == *draft_id)
                        .cloned()
                    else {
                        return ActionOutcome::none();
                    };
                    let account_id = store
                        .calendar
                        .sources
                        .iter()
                        .find(|s| s.id == draft.form.source_id)
                        .map(|s| s.account_id.clone())
                        .or_else(|| {
                            store
                                .calendar
                                .sources
                                .first()
                                .map(|s| s.account_id.clone())
                        })
                        .unwrap_or_default();
                    let guests: Vec<String> = draft
                        .form
                        .guests
                        .split(',')
                        .map(|g| g.trim().to_string())
                        .filter(|g| !g.is_empty())
                        .collect();
                    let req_id = allocate_calendar_id("avail");
                    *request_id = Some(req_id.clone());

                    if !store.calendar.live_mode {
                        let demo_rec = build_demo_availability_result(
                            &req_id,
                            draft_id,
                            &account_id,
                            date,
                            *window_start_min,
                            *window_end_min,
                            *duration_mins,
                            zone,
                            &guests,
                            store,
                        );
                        store.calendar.availabilities.retain(|a| a.id != req_id);
                        store.calendar.availabilities.push(demo_rec);
                    }

                    ActionOutcome::none().with_effect(Effect::CalendarCheckAvailability {
                        request_id: req_id,
                        draft_id: draft_id.clone(),
                        account_id,
                        date: date.clone(),
                        window_start_min: *window_start_min,
                        window_end_min: *window_end_min,
                        duration_mins: *duration_mins,
                        zone: zone.clone(),
                        guests,
                    })
                }
                "avail.use_time" => {
                    let Some(avail) = current_availability(store, draft_id, request_id.as_deref())
                        .cloned()
                    else {
                        return ActionOutcome::none();
                    };
                    let Some(draft) = store.calendar.drafts.iter_mut().find(|d| d.id == *draft_id)
                    else {
                        return ActionOutcome::none();
                    };
                    if draft.is_locked() {
                        return ActionOutcome::none();
                    }
                    if is_availability_stale(
                        &avail,
                        draft,
                        date,
                        *window_start_min,
                        *window_end_min,
                        zone,
                        store.calendar.now_ms,
                    ) {
                        return ActionOutcome::none();
                    }
                    let start_m = (*selected_start_min).clamp(*window_start_min, 1425);
                    let end_m = start_m.saturating_add(*duration_mins).min(1440);
                    draft.form.all_day = false;
                    draft.form.start = format!("{date}T{}", format_hm(start_m));
                    draft.form.end = if end_m >= 1440 {
                        let next_day = CivilDate::parse(date)
                            .map(|d| d.add_days(1).format())
                            .unwrap_or_else(|| date.clone());
                        format!("{next_day}T00:00")
                    } else {
                        format!("{date}T{}", format_hm(end_m))
                    };
                    draft.form.zone = zone.clone();
                    draft.revision = draft.revision.saturating_add(1);
                    draft.updated_at_ms = store.calendar.now_ms;
                    let updated_draft = draft.clone();
                    let mut out = ActionOutcome::close_self();
                    if store.calendar.live_mode {
                        out.emitted.push(Effect::CalendarSaveDraft {
                            draft: Box::new(updated_draft),
                        });
                    }
                    out
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::CalendarSources { .. } => {
            let (rows, tags) = sources_list_source(store);
            let targets = panel
                .list_state()
                .map(|ls| ls.action_target_keys(&rows, &tags))
                .unwrap_or_default();
            match action_id {
                "sources.toggle_visible" => {
                    let Some(sid) = targets.first().cloned() else {
                        return ActionOutcome::none();
                    };
                    let mut next_vis = true;
                    if let Some(src) = store.calendar.sources.iter_mut().find(|s| s.id == sid) {
                        src.visible = !src.visible;
                        next_vis = src.visible;
                    }
                    ActionOutcome::none().with_effect(Effect::CalendarSetSourceVisible {
                        source_id: sid,
                        visible: next_vis,
                    })
                }
                "sources.show_events" => {
                    let Some(sid) = targets.first().cloned() else {
                        return ActionOutcome::none();
                    };
                    ActionOutcome::open_child(
                        NavTarget::new(
                            "calendar.grid",
                            format!("filter:@source:{sid}"),
                            "Calendar Events",
                        ),
                        false,
                    )
                }
                "sources.new_event" => {
                    let Some(sid) = targets.first().cloned() else {
                        return ActionOutcome::none();
                    };
                    if !store
                        .calendar
                        .sources
                        .iter()
                        .any(|s| s.id == sid && s.writable())
                    {
                        return ActionOutcome::none();
                    }
                    ActionOutcome::open_child(
                        NavTarget::new("calendar.draft", format!("new:source:{sid}"), "New Event"),
                        false,
                    )
                }
                "sources.sync" => ActionOutcome::none().with_effect(Effect::CalendarSync {
                    account_id: None,
                }),
                "sources.accounts" => ActionOutcome::open_child(
                    NavTarget::new("accounts.list", "all", "Accounts"),
                    false,
                ),
                _ => ActionOutcome::none(),
            }
        }
        _ => ActionOutcome::none(),
    }
}

fn maybe_ensure_range(anchor: CivilDate, day_count: u8, store: &DemoStore) -> ActionOutcome {
    if !store.calendar.live_mode {
        return ActionOutcome::none();
    }
    let start = grid_visible_start_date(anchor, day_count).format();
    let end = grid_visible_start_date(anchor, day_count)
        .add_days(day_count as i64)
        .format();
    if store.calendar.sync.window_start_date.is_empty()
        || start < store.calendar.sync.window_start_date
        || end > store.calendar.sync.window_end_date
    {
        ActionOutcome::none().with_effect(Effect::CalendarEnsureRange {
            start_date: start,
            end_date: end,
        })
    } else {
        ActionOutcome::none()
    }
}

fn maybe_ensure_month_range(year: i32, month: u32, store: &DemoStore) -> ActionOutcome {
    if !store.calendar.live_mode {
        return ActionOutcome::none();
    }
    let first = CivilDate {
        year,
        month,
        day: 1,
    };
    let start = first.monday_of_week().format();
    let end = first.monday_of_week().add_days(42).format();
    if store.calendar.sync.window_start_date.is_empty()
        || start < store.calendar.sync.window_start_date
        || end > store.calendar.sync.window_end_date
    {
        ActionOutcome::none().with_effect(Effect::CalendarEnsureRange {
            start_date: start,
            end_date: end,
        })
    } else {
        ActionOutcome::none()
    }
}

fn validate_draft_form_basic(form: &CalendarDraftForm, store: &DemoStore) -> Result<(), String> {
    if form.source_id.trim().is_empty() {
        return Err("Select a writable calendar first.".into());
    }
    if let Some(src) = store.calendar.sources.iter().find(|s| s.id == form.source_id)
        && !src.writable()
    {
        return Err(format!("Calendar '{}' is read-only.", src.title));
    }
    if form.start.trim().is_empty() || form.end.trim().is_empty() {
        return Err("Start and end times are required.".into());
    }
    if form.all_day {
        let Some(sd) = CivilDate::parse(&form.start) else {
            return Err("All-day start must be YYYY-MM-DD.".into());
        };
        let Some(ed) = CivilDate::parse(&form.end) else {
            return Err("All-day end must be YYYY-MM-DD (exclusive).".into());
        };
        if ed <= sd {
            return Err("All-day end date must be after start date (exclusive).".into());
        }
    } else {
        if CivilDate::parse(&form.start).is_none() || extract_time_mins(&form.start).is_none() {
            return Err("Start must be YYYY-MM-DDTHH:MM (or RFC3339).".into());
        }
        if CivilDate::parse(&form.end).is_none() || extract_time_mins(&form.end).is_none() {
            return Err("End must be YYYY-MM-DDTHH:MM (or RFC3339).".into());
        }
        if form.end <= form.start {
            return Err("End time must be after start time.".into());
        }
    }
    Ok(())
}

pub(crate) fn upsert_store_draft(store: &mut DemoStore, draft: &CalendarDraftRecord) {
    if let Some(existing) = store.calendar.drafts.iter_mut().find(|d| d.id == draft.id) {
        *existing = draft.clone();
    } else {
        store.calendar.drafts.push(draft.clone());
    }
}

fn apply_demo_draft_commit(store: &mut DemoStore, draft: &CalendarDraftRecord) {
    let start_date = CivilDate::parse(&draft.form.start)
        .map(CivilDate::format)
        .unwrap_or_else(|| store.calendar.today_date.clone());
    let end_date = CivilDate::parse(&draft.form.end)
        .map(CivilDate::format)
        .unwrap_or_else(|| start_date.clone());
    let start_min = if draft.form.all_day {
        0
    } else {
        extract_time_mins(&draft.form.start).unwrap_or(540)
    };
    let end_min = if draft.form.all_day {
        1440
    } else {
        extract_time_mins(&draft.form.end).unwrap_or(start_min + 60)
    };
    let src = store
        .calendar
        .sources
        .iter()
        .find(|s| s.id == draft.form.source_id)
        .cloned();
    let (account_id, account_email, cal_title, is_primary) = src
        .map(|s| (s.account_id, s.account_email, s.title, s.is_primary))
        .unwrap_or_else(|| ("demo".into(), "demo@local".into(), "Work".into(), true));
    let time_label = if draft.form.all_day {
        "All day".into()
    } else {
        format!("{} – {}", format_hm(start_min), format_hm(end_min))
    };
    let when_label = format!("{start_date} · {time_label} ({})", draft.form.zone);
    let (video_url, video_provider) = if draft.form.meet {
        (
            Some("https://meet.google.com/demo-meet-room".into()),
            Some("Google Meet".into()),
        )
    } else {
        crate::calendar_model::extract_video_call(
            None,
            None,
            &draft.form.location,
            &draft.form.notes,
        )
        .map(|(u, p)| (Some(u), Some(p)))
        .unwrap_or((None, None))
    };

    if let Some(eid) = draft.event_id.as_deref()
        && let Some(ev) = store.calendar.events.iter_mut().find(|e| e.id == eid)
    {
        ev.title = draft.form.title.clone();
        ev.start_date = start_date;
        ev.end_date = end_date;
        ev.start_min = start_min;
        ev.end_min = end_min;
        ev.all_day = draft.form.all_day;
        ev.event_tz = draft.form.zone.clone();
        ev.time_label = time_label;
        ev.when_label = when_label;
        ev.location = draft.form.location.clone();
        ev.description_plain = draft.form.notes.clone();
        ev.description_doc = Some(RichDoc::plain_text(&draft.form.notes));
        ev.transparent = !draft.form.busy;
        ev.visibility = draft.form.visibility.clone();
        ev.reminders_summary = draft.form.reminders.clone();
        ev.video_url = video_url;
        ev.video_provider = video_provider;
        return;
    }

    let id = allocate_calendar_id("ev");
    store.calendar.events.push(CalendarEventRecord {
        id: id.clone(),
        source_id: draft.form.source_id.clone(),
        account_id,
        account_email: account_email.clone(),
        calendar_title: cal_title,
        remote_id: id,
        ical_uid: allocate_calendar_id("ical"),
        recurring_event_id: None,
        title: draft.form.title.clone(),
        start_ms: store.calendar.now_ms + 3_600_000,
        end_ms: store.calendar.now_ms + 7_200_000,
        start_date,
        end_date,
        start_min,
        end_min,
        all_day: draft.form.all_day,
        event_tz: draft.form.zone.clone(),
        event_start_iso: draft.form.start.clone(),
        event_end_iso: draft.form.end.clone(),
        time_label,
        when_label,
        location: draft.form.location.clone(),
        description_plain: draft.form.notes.clone(),
        description_doc: Some(RichDoc::plain_text(&draft.form.notes)),
        organizer_email: account_email,
        organizer_name: "You".into(),
        attendees: Vec::new(),
        self_response: RsvpStatus::Accepted,
        status: "confirmed".into(),
        event_type: "default".into(),
        visibility: draft.form.visibility.clone(),
        transparent: !draft.form.busy,
        recurrence_summary: draft.form.recurrence.clone(),
        recurrence_rules: if draft.form.recurrence.trim().is_empty() {
            Vec::new()
        } else {
            vec![draft.form.recurrence.clone()]
        },
        reminders_summary: draft.form.reminders.clone(),
        video_url,
        video_provider,
        html_link: None,
        etag: "\"demo-etag\"".into(),
        is_primary_calendar: is_primary,
        can_edit: true,
        can_rsvp: false,
        can_delete: true,
        is_organizer: true,
        guests_can_modify: draft.form.guests_can_modify,
        guests_can_invite: draft.form.guests_can_invite,
        guests_can_see_other_guests: draft.form.guests_can_see_other_guests,
        has_pending_op: false,
        pending_op_error: None,
    });
}

fn current_availability<'a>(
    store: &'a DemoStore,
    draft_id: &str,
    request_id: Option<&str>,
) -> Option<&'a crate::calendar_model::CalendarAvailabilityRecord> {
    if let Some(rid) = request_id
        && let Some(rec) = store.calendar.availabilities.iter().find(|a| a.id == rid)
    {
        return Some(rec);
    }
    store
        .calendar
        .availabilities
        .iter()
        .rev()
        .find(|a| a.draft_id == draft_id)
}

fn is_availability_stale(
    avail: &crate::calendar_model::CalendarAvailabilityRecord,
    draft: &CalendarDraftRecord,
    date: &str,
    window_start_min: u16,
    window_end_min: u16,
    zone: &str,
    now_ms: i64,
) -> bool {
    if avail.state != "ready" {
        return true;
    }
    if avail.date != date
        || avail.window_start_min != window_start_min
        || avail.window_end_min != window_end_min
        || avail.zone != zone
    {
        return true;
    }
    if avail.guests_fingerprint != draft_guest_fingerprint(&draft.form.guests) {
        return true;
    }
    now_ms.saturating_sub(avail.checked_at_ms) > AVAILABILITY_STALE_MS
}

#[allow(clippy::too_many_arguments)]
fn build_demo_availability_result(
    req_id: &str,
    draft_id: &str,
    account_id: &str,
    date: &str,
    window_start_min: u16,
    window_end_min: u16,
    duration_mins: u16,
    zone: &str,
    guests: &[String],
    store: &DemoStore,
) -> crate::calendar_model::CalendarAvailabilityRecord {
    let mut tracks = Vec::new();
    let mut you_busy = Vec::new();
    for ev in &store.calendar.events {
        if !ev.all_day && ev.overlaps_date(date) && !ev.transparent && !ev.is_declined() {
            you_busy.push(crate::calendar_model::TrackBusyBlock {
                start_min: ev.start_min,
                end_min: ev.end_min,
                title: ev.title.clone(),
                time_label: ev.time_label.clone(),
                location: ev.location.clone(),
                calendar_label: ev.calendar_title.clone(),
                is_private: false,
            });
        }
    }
    tracks.push(AvailabilityTrack {
        id: "you".into(),
        label: "You".into(),
        detail: "All owned calendars".into(),
        coverage: TrackCoverage::Checked,
        optional: false,
        busy: you_busy,
    });
    for g in guests {
        let optional = g.starts_with('?');
        let email = g.trim_start_matches('?').trim().to_string();
        let is_external = email.contains("external") || email.contains("ava");
        tracks.push(AvailabilityTrack {
            id: email.clone(),
            label: email.clone(),
            detail: if is_external {
                "No access (notFound)".into()
            } else {
                "via Work".into()
            },
            coverage: if is_external {
                TrackCoverage::Unknown
            } else {
                TrackCoverage::Checked
            },
            optional,
            busy: if is_external {
                Vec::new()
            } else {
                vec![crate::calendar_model::TrackBusyBlock {
                    start_min: 11 * 60,
                    end_min: 12 * 60,
                    title: "Busy".into(),
                    time_label: "11:00 – 12:00".into(),
                    location: String::new(),
                    calendar_label: email.clone(),
                    is_private: true,
                }]
            },
        });
    }
    crate::calendar_model::CalendarAvailabilityRecord {
        id: req_id.to_string(),
        draft_id: draft_id.to_string(),
        account_id: account_id.to_string(),
        date: date.to_string(),
        window_start_min,
        window_end_min,
        duration_mins,
        zone: zone.to_string(),
        guests_fingerprint: draft_guest_fingerprint(&guests.join(", ")),
        state: "ready".into(),
        checked_at_ms: store.calendar.now_ms,
        last_error: None,
        tracks,
    }
}

// =============================================================================
// Panel Views
// =============================================================================

pub(super) fn view(
    panel: &PanelInstance,
    store: &DemoStore,
    effective_width_units: u8,
) -> PanelView {
    let today = current_today_date(store);

    match &panel.state {
        PanelState::CalendarGrid {
            anchor_date,
            explicit_days,
            selected_event_id,
            filter_text,
            filter_focused,
            all_day_expanded,
        } => {
            let day_count = resolved_grid_day_count(*explicit_days, effective_width_units, false);
            let anchor = CivilDate::parse(anchor_date).unwrap_or(today);
            let start = grid_visible_start_date(anchor, day_count);
            let end = start.add_days(day_count as i64 - 1);
            let title = if day_count == 1 {
                format!("{} {} {}", start.weekday_short(), start.month_short(), start.day)
            } else if start.month == end.month {
                format!("{} {} – {}, {}", start.month_short(), start.day, end.day, start.year)
            } else {
                format!(
                    "{} {} – {} {}, {}",
                    start.month_short(),
                    start.day,
                    end.month_short(),
                    end.day,
                    end.year
                )
            };

            let (grid_model, ordered_ids) = build_time_grid_model(
                anchor_date,
                day_count,
                selected_event_id.as_deref(),
                filter_text,
                *filter_focused,
                *all_day_expanded,
                store,
            );

            let has_cal_accounts = !store.calendar.sources.is_empty();
            let mut stats = vec![
                InlineStat {
                    label: "view".into(),
                    value: grid_model.day_count_label.clone(),
                    tone: Tone::Neutral,
                },
                InlineStat {
                    label: "events".into(),
                    value: ordered_ids.len().to_string(),
                    tone: Tone::Neutral,
                },
            ];
            if store.calendar.sync.syncing {
                stats.push(InlineStat {
                    label: "sync".into(),
                    value: "syncing…".into(),
                    tone: Tone::Strong,
                });
            } else if let Some(ref err) = store.calendar.sync.last_error {
                stats.push(InlineStat {
                    label: "error".into(),
                    value: err.chars().take(40).collect(),
                    tone: Tone::Alert,
                });
            }

            let mut bricks = vec![Brick::Header {
                eyebrow: Some("CALENDAR".into()),
                title: title.clone(),
                stats,
            }];
            if !has_cal_accounts && store.calendar.live_mode {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Neutral),
                    content: "No Google Calendar account is enabled. Open Accounts to enable Calendar on a Google connection.".into(),
                }]));
            }
            bricks.push(Brick::TimeGrid(grid_model));

            let actions = vec![
                PanelAction::new("cal.new_event", "New Event")
                    .shortcut("c")
                    .tone(Tone::Strong),
                PanelAction::new("cal.filter", "Filter").shortcut("/"),
                PanelAction::new("cal.today", "Today").shortcut("t"),
                PanelAction::new("cal.prev", "Prev").shortcut("["),
                PanelAction::new("cal.next", "Next").shortcut("]"),
                PanelAction::new("cal.cycle_view", "View: Grid").shortcut("g"),
                PanelAction::new("cal.sources", "Calendars").shortcut("s"),
                PanelAction::new("cal.sync", "Sync").shortcut("⇧R"),
                PanelAction::new("cal.accounts", "Accounts")
                    .shortcut("⇧A")
                    .tone(if !has_cal_accounts && store.calendar.live_mode {
                        Tone::Strong
                    } else {
                        Tone::Neutral
                    }),
            ];

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Calendar".into(),
                eyebrow: "CALENDAR".into(),
                title,
                about: format!(
                    "Time-Grid ({}..{}, {}, {} event(s), filter='{}', {})",
                    start.format(),
                    end.format(),
                    store.calendar.display_zone,
                    ordered_ids.len(),
                    filter_text,
                    build_sync_status_line(store),
                ),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "grid_events".into(),
                    sql: format!(
                        "SELECT id, title, start_date, end_date, all_day, video_provider FROM calendar_events WHERE active = 1 AND end_date >= '{}' AND start_date <= '{}' ORDER BY start_ms ASC;",
                        sql_escape(&start.format()),
                        sql_escape(&end.format())
                    ),
                    rows_returned: ordered_ids.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::CalendarAgenda { day_scope, list } => {
            let (rows, tags) = agenda_list_source(day_scope.as_deref(), &list.filter_text, store);
            let vm = list.project(&rows, &tags);
            let title = panel_title(&panel.state, store);
            let has_visible = !vm.rows.is_empty();
            let mut stats = vec![InlineStat {
                label: "events".into(),
                value: vm.matched_count.to_string(),
                tone: Tone::Neutral,
            }];
            if store.calendar.sync.syncing {
                stats.push(InlineStat {
                    label: "sync".into(),
                    value: "syncing…".into(),
                    tone: Tone::Strong,
                });
            }
            let actions = vec![
                PanelAction::new("list.open", "Open")
                    .shortcut("⏎")
                    .tone(Tone::Strong)
                    .enabled(has_visible),
                PanelAction::new("list.filter", "Filter").shortcut("/"),
                PanelAction::new("cal.new_event", "New Event").shortcut("c"),
                PanelAction::new("cal.today", "Today").shortcut("t"),
                PanelAction::new("cal.cycle_view", "View: Agenda").shortcut("g"),
                PanelAction::new("cal.sources", "Calendars").shortcut("s"),
                PanelAction::new("cal.sync", "Sync").shortcut("⇧R"),
                PanelAction::new("cal.accounts", "Accounts").shortcut("⇧A"),
            ];
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Calendar Agenda".into(),
                eyebrow: "CALENDAR".into(),
                title: title.clone(),
                about: format!(
                    "Agenda (day={:?}, filter='{}', {} event(s), {})",
                    day_scope,
                    list.filter_text,
                    vm.matched_count,
                    build_sync_status_line(store),
                ),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("CALENDAR".into()),
                        title,
                        stats,
                    },
                    Brick::ListView(vm),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "agenda_events".into(),
                    sql: "SELECT id, title, start_date, start_ms, end_ms, self_response FROM calendar_events WHERE active = 1 ORDER BY start_ms ASC;".into(),
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::CalendarMonth {
            year,
            month,
            selected_date,
            selected_event_id,
            filter_text,
            filter_focused,
        } => {
            let month_model = build_month_grid_model(
                *year,
                *month,
                selected_date,
                selected_event_id.as_deref(),
                filter_text,
                *filter_focused,
                store,
            );
            let title = month_model.month_label.clone();
            let actions = vec![
                PanelAction::new("cal.open_day", "Open Day")
                    .shortcut("⏎")
                    .tone(Tone::Strong),
                PanelAction::new("cal.new_event", "New Event").shortcut("c"),
                PanelAction::new("cal.filter", "Filter").shortcut("/"),
                PanelAction::new("cal.today", "Today").shortcut("t"),
                PanelAction::new("cal.prev", "Prev").shortcut("["),
                PanelAction::new("cal.next", "Next").shortcut("]"),
                PanelAction::new("cal.cycle_view", "View: Month").shortcut("g"),
                PanelAction::new("cal.sources", "Calendars").shortcut("s"),
                PanelAction::new("cal.sync", "Sync").shortcut("⇧R"),
                PanelAction::new("cal.accounts", "Accounts").shortcut("⇧A"),
            ];
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Calendar Month".into(),
                eyebrow: "CALENDAR".into(),
                title: title.clone(),
                about: format!(
                    "Month ({:04}-{:02}, selected={}, filter='{}', {})",
                    year,
                    month,
                    selected_date,
                    filter_text,
                    build_sync_status_line(store),
                ),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("CALENDAR".into()),
                        title,
                        stats: vec![InlineStat {
                            label: "selected".into(),
                            value: selected_date.clone(),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::MonthGrid(month_model),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "month_events".into(),
                    sql: format!(
                        "SELECT id, title, start_date, end_date, all_day FROM calendar_events WHERE active = 1 AND start_date <= '{:04}-{:02}-31' ORDER BY start_ms ASC;",
                        year, month
                    ),
                    rows_returned: store.calendar.events.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::CalendarEvent {
            event_id,
            confirm_delete,
            delete_scope,
            delete_notify,
        } => {
            let Some(ev) = store.calendar.events.iter().find(|e| e.id == *event_id) else {
                return empty_panel_view(panel, "Event unavailable");
            };
            let title = if ev.title.trim().is_empty() {
                "(untitled event)".to_string()
            } else {
                ev.title.clone()
            };
            let mut stats = Vec::new();
            if ev.has_pending_op {
                stats.push(InlineStat {
                    label: "sync".into(),
                    value: "pending…".into(),
                    tone: Tone::Strong,
                });
            }
            if ev.self_response != RsvpStatus::None {
                stats.push(InlineStat {
                    label: "rsvp".into(),
                    value: ev.self_response.short_label().into(),
                    tone: if ev.needs_reply() {
                        Tone::Signal
                    } else {
                        Tone::Neutral
                    },
                });
            }
            if !ev.can_edit {
                stats.push(InlineStat {
                    label: "access".into(),
                    value: "read-only".into(),
                    tone: Tone::Neutral,
                });
            }

            let mut meta = vec![
                MetaEntry {
                    key: "When".into(),
                    value: ev.when_label.clone(),
                    link: None,
                },
                MetaEntry {
                    key: "Calendar".into(),
                    value: format!("{} ({})", ev.calendar_title, ev.account_email),
                    link: Some(NavTarget::new("calendar.sources", "all", "Calendars")),
                },
            ];
            if !ev.recurrence_summary.is_empty() {
                meta.push(MetaEntry {
                    key: "Repeats".into(),
                    value: ev.recurrence_summary.clone(),
                    link: None,
                });
            }
            if let Some(ref url) = ev.video_url {
                let provider = ev.video_provider.as_deref().unwrap_or("Video Call");
                meta.push(MetaEntry {
                    key: "Video".into(),
                    value: format!("{provider} · {url}"),
                    link: None,
                });
            }
            if !ev.location.trim().is_empty() {
                meta.push(MetaEntry {
                    key: "Location".into(),
                    value: ev.location.clone(),
                    link: None,
                });
            }
            if !ev.organizer_email.is_empty() {
                let org = if ev.organizer_name.is_empty() {
                    ev.organizer_email.clone()
                } else {
                    format!("{} <{}>", ev.organizer_name, ev.organizer_email)
                };
                meta.push(MetaEntry {
                    key: "Organizer".into(),
                    value: org,
                    link: None,
                });
            }
            if !ev.attendees.is_empty() {
                let guest_list = ev
                    .attendees
                    .iter()
                    .map(|a| {
                        let name = if a.display_name.is_empty() {
                            a.email.as_str()
                        } else {
                            a.display_name.as_str()
                        };
                        let opt = if a.optional { " (opt)" } else { "" };
                        let g = a.response.glyph();
                        if g.is_empty() {
                            format!("{name}{opt}")
                        } else {
                            format!("{g} {name}{opt}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                meta.push(MetaEntry {
                    key: format!("Guests ({})", ev.attendees.len()),
                    value: guest_list,
                    link: None,
                });
            }
            if !ev.reminders_summary.is_empty() {
                meta.push(MetaEntry {
                    key: "Reminders".into(),
                    value: ev.reminders_summary.clone(),
                    link: None,
                });
            }
            meta.push(MetaEntry {
                key: "Status".into(),
                value: format!(
                    "{} · {}",
                    if ev.transparent { "Free" } else { "Busy" },
                    if ev.visibility.is_empty() {
                        "default"
                    } else {
                        ev.visibility.as_str()
                    }
                ),
                link: None,
            });

            let mut bricks = vec![
                Brick::Header {
                    eyebrow: Some("EVENT".into()),
                    title: title.clone(),
                    stats,
                },
                Brick::Meta(meta),
            ];
            if let Some(ref err) = ev.pending_op_error {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: format!("Pending write failed: {err}"),
                }]));
            }
            if ev.is_special_event_type() {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Neutral),
                    content: format!(
                        "Special Google Calendar event type ('{}'). Press O to edit in Google Calendar.",
                        ev.event_type
                    ),
                }]));
            }
            if *confirm_delete {
                let mut del_fields = Vec::new();
                if ev.is_recurring() {
                    del_fields.push(FormField::Select {
                        id: "delete_scope".into(),
                        label: "DELETE SCOPE".into(),
                        selected_value: delete_scope.as_str().into(),
                        options: vec![
                            SelectOption {
                                value: "this".into(),
                                label: "This event".into(),
                                detail: None,
                            },
                            SelectOption {
                                value: "following".into(),
                                label: "This & following".into(),
                                detail: None,
                            },
                            SelectOption {
                                value: "all".into(),
                                label: "All events".into(),
                                detail: None,
                            },
                        ],
                    });
                }
                if ev.is_organizer && !ev.attendees.is_empty() {
                    del_fields.push(FormField::Toggle {
                        id: "delete_notify".into(),
                        label: "NOTIFY GUESTS".into(),
                        checked: *delete_notify,
                        detail: Some("Send cancellation notice".into()),
                        read_only: false,
                    });
                }
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: if ev.is_organizer {
                        "Confirm cancelling/deleting this event from Google Calendar.".into()
                    } else {
                        "Confirm removing your copy of this event (does not cancel the organizer's meeting).".into()
                    },
                }]));
                if !del_fields.is_empty() {
                    bricks.push(Brick::Form(del_fields));
                }
            }
            if let Some(ref doc) = ev.description_doc {
                if !doc.is_empty() {
                    bricks.push(Brick::RichDocument(doc.clone()));
                }
            } else if !ev.description_plain.trim().is_empty() {
                bricks.push(Brick::RichDocument(RichDoc::plain_text(&ev.description_plain)));
            }

            let mut actions = Vec::new();
            if *confirm_delete {
                actions.push(
                    PanelAction::new("event.delete_confirm", "Confirm Delete")
                        .shortcut("⌘⏎")
                        .tone(Tone::Alert),
                );
                actions.push(PanelAction::new("event.delete_cancel", "Cancel").shortcut("Esc"));
            } else {
                if let Some(ref vp) = ev.video_provider {
                    actions.push(
                        PanelAction::new("event.join_call", format!("Join {vp}"))
                            .shortcut("v")
                            .preview_shortcut("v")
                            .tone(Tone::Strong),
                    );
                }
                if ev.can_rsvp {
                    actions.push(
                        PanelAction::new("event.rsvp_yes", "Yes")
                            .shortcut("y")
                            .preview_shortcut("y")
                            .tone(if ev.self_response == RsvpStatus::Accepted {
                                Tone::Strong
                            } else {
                                Tone::Neutral
                            }),
                    );
                    actions.push(
                        PanelAction::new("event.rsvp_maybe", "Maybe")
                            .shortcut("m")
                            .preview_shortcut("m")
                            .tone(if ev.self_response == RsvpStatus::Tentative {
                                Tone::Strong
                            } else {
                                Tone::Neutral
                            }),
                    );
                    actions.push(
                        PanelAction::new("event.rsvp_no", "No")
                            .shortcut("n")
                            .preview_shortcut("n")
                            .tone(if ev.self_response == RsvpStatus::Declined {
                                Tone::Strong
                            } else {
                                Tone::Neutral
                            }),
                    );
                }
                if ev.can_edit && !ev.is_special_event_type() {
                    actions.push(
                        PanelAction::new("event.edit", "Edit")
                            .shortcut("e")
                            .preview_shortcut("e"),
                    );
                }
                actions.push(
                    PanelAction::new("event.duplicate", "Duplicate")
                        .shortcut("d")
                        .preview_shortcut("d"),
                );
                if ev.html_link.is_some() {
                    actions.push(
                        PanelAction::new("event.open_google", "Open in Google")
                            .shortcut("o")
                            .preview_shortcut("o"),
                    );
                }
                if ev.can_delete {
                    actions.push(
                        PanelAction::new("event.delete_prompt", "Delete")
                            .shortcut("⌫")
                            .preview_shortcut("⌫")
                            .tone(Tone::Alert),
                    );
                }
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Event".into(),
                eyebrow: "EVENT".into(),
                title,
                about: format!(
                    "Event id={} source={} account={} etag={} can_edit={} recurring={}",
                    ev.id,
                    ev.source_id,
                    ev.account_email,
                    ev.etag,
                    ev.can_edit,
                    ev.is_recurring()
                ),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "load_event".into(),
                    sql: format!(
                        "SELECT id, source_id, title, start_ms, end_ms, etag, self_response, video_url FROM calendar_events WHERE id = '{}';",
                        sql_escape(&ev.id)
                    ),
                    rows_returned: 1,
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::CalendarDraft {
            draft,
            notes,
            dirty,
            validation_error,
            restore_state,
        } => {
            if *restore_state != super::DraftRestoreState::Ready {
                let is_missing = *restore_state == super::DraftRestoreState::Missing;
                let bricks = vec![
                    Brick::Header {
                        eyebrow: Some("CALENDAR DRAFT".into()),
                        title: if is_missing {
                            "Event draft unavailable".into()
                        } else {
                            "Loading event draft...".into()
                        },
                        stats: vec![InlineStat {
                            label: "state".into(),
                            value: if is_missing {
                                "unavailable".into()
                            } else {
                                "loading".into()
                            },
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::Text(vec![TextRunBlock {
                        kind: if is_missing {
                            TextKind::Callout(Tone::Neutral)
                        } else {
                            TextKind::Body
                        },
                        content: if is_missing {
                            "This event draft is no longer available — it may have been saved or discarded."
                                .into()
                        } else {
                            "Waiting for Calendar sync to load this draft...".into()
                        },
                    }]),
                ];
                let actions = if is_missing {
                    vec![PanelAction::new("cal_draft.close_missing", "Close")]
                } else {
                    Vec::new()
                };
                return PanelView {
                    id: panel.id,
                    key: panel.key.clone(),
                    kind_label: "Event Draft".into(),
                    eyebrow: "DRAFT".into(),
                    title: if is_missing {
                        "draft unavailable".into()
                    } else {
                        "loading draft".into()
                    },
                    about: if is_missing {
                        "Calendar draft unavailable".into()
                    } else {
                        "Loading restored calendar draft".into()
                    },
                    max_width: panel.max_width,
                    document: UiDocument::new(bricks),
                    actions,
                    sql_queries: Vec::new(),
                    supports_local_undo: false,
                    is_editable: false,
                    custom_panel_generation: 0,
                };
            }
            let is_edit = draft.event_id.is_some();
            let title = if is_edit {
                "edit event".to_string()
            } else {
                "new event".to_string()
            };
            let source_options: Vec<SelectOption> = store
                .calendar
                .sources
                .iter()
                .filter(|s| s.writable() || s.id == draft.form.source_id)
                .map(|s| SelectOption {
                    value: s.id.clone(),
                    label: s.title.clone(),
                    detail: Some(s.account_email.clone()),
                })
                .collect();
            let selected_src = store
                .calendar
                .sources
                .iter()
                .find(|s| s.id == draft.form.source_id);
            let supports_meet = selected_src.is_some_and(|s| s.supports_meet);

            let guest_suggestions = dedup_preserve_order(
                store
                    .calendar
                    .known_guests
                    .iter()
                    .cloned()
                    .chain(store.mail.known_contacts.iter().cloned())
                    .chain(store.mail.accounts.iter().map(|a| a.email.clone())),
            );
            let tz_suggestions: Vec<String> = COMMON_TIMEZONES.iter().map(|s| (*s).into()).collect();
            let rem_suggestions: Vec<String> = REMINDER_PRESETS.iter().map(|s| (*s).into()).collect();
            let rrule_suggestions: Vec<String> =
                RECURRENCE_PRESETS.iter().map(|s| (*s).into()).collect();

            let locked = draft.is_locked();

            let mut fields = vec![FormField::TextLine {
                id: "title".into(),
                label: "TITLE".into(),
                value: draft.form.title.clone(),
                placeholder: "Event title".into(),
                secret: false,
                read_only: locked,
                suggestions: Vec::new(),
            }];
            if is_edit || locked {
                fields.push(FormField::TextLine {
                    id: "calendar_ro".into(),
                    label: "CALENDAR".into(),
                    value: selected_src
                        .map(|s| format!("{} ({})", s.title, s.account_email))
                        .unwrap_or_else(|| draft.form.source_id.clone()),
                    placeholder: String::new(),
                    secret: false,
                    read_only: true,
                    suggestions: Vec::new(),
                });
            } else {
                fields.push(FormField::Select {
                    id: "source_id".into(),
                    label: "CALENDAR".into(),
                    selected_value: draft.form.source_id.clone(),
                    options: source_options,
                });
            }
            fields.push(FormField::Toggle {
                id: "all_day".into(),
                label: "ALL DAY".into(),
                checked: draft.form.all_day,
                detail: Some(if draft.form.all_day {
                    "Exclusive end date (YYYY-MM-DD)".into()
                } else {
                    "Local YYYY-MM-DDTHH:MM".into()
                }),
                read_only: locked,
            });
            fields.push(FormField::TextLine {
                id: "start".into(),
                label: "START".into(),
                value: draft.form.start.clone(),
                placeholder: if draft.form.all_day {
                    "YYYY-MM-DD".into()
                } else {
                    "YYYY-MM-DDTHH:MM".into()
                },
                secret: false,
                read_only: locked,
                suggestions: Vec::new(),
            });
            fields.push(FormField::TextLine {
                id: "end".into(),
                label: "END".into(),
                value: draft.form.end.clone(),
                placeholder: if draft.form.all_day {
                    "YYYY-MM-DD (exclusive)".into()
                } else {
                    "YYYY-MM-DDTHH:MM".into()
                },
                secret: false,
                read_only: locked,
                suggestions: Vec::new(),
            });
            fields.push(FormField::TextLine {
                id: "zone".into(),
                label: "TIME ZONE".into(),
                value: draft.form.zone.clone(),
                placeholder: "Europe/Berlin".into(),
                secret: false,
                read_only: locked,
                suggestions: tz_suggestions,
            });
            fields.push(FormField::TextLine {
                id: "guests".into(),
                label: "GUESTS".into(),
                value: draft.form.guests.clone(),
                placeholder: "alice@example.com, ?optional@example.com".into(),
                secret: false,
                read_only: locked,
                suggestions: guest_suggestions,
            });
            fields.push(FormField::TextLine {
                id: "location".into(),
                label: "LOCATION".into(),
                value: draft.form.location.clone(),
                placeholder: "Room, address, or meeting URL".into(),
                secret: false,
                read_only: locked,
                suggestions: store.calendar.known_locations.clone(),
            });
            if supports_meet || draft.form.meet {
                fields.push(FormField::Toggle {
                    id: "meet".into(),
                    label: "GOOGLE MEET".into(),
                    checked: draft.form.meet,
                    detail: draft.meet_status_label.clone().or_else(|| {
                        if supports_meet {
                            Some("Create conference link on save".into())
                        } else {
                            Some("Calendar does not advertise Meet".into())
                        }
                    }),
                    read_only: locked || !supports_meet,
                });
            }
            fields.push(FormField::Select {
                id: "recurrence_preset".into(),
                label: "REPEAT".into(),
                selected_value: draft.form.recurrence_preset.clone(),
                options: vec![
                    SelectOption { value: "none".into(), label: "None".into(), detail: None },
                    SelectOption { value: "daily".into(), label: "Daily".into(), detail: None },
                    SelectOption { value: "weekly".into(), label: "Weekly".into(), detail: None },
                    SelectOption { value: "monthly".into(), label: "Monthly".into(), detail: None },
                    SelectOption { value: "yearly".into(), label: "Yearly".into(), detail: None },
                    SelectOption { value: "custom".into(), label: "Custom".into(), detail: None },
                ],
            });
            if draft.form.recurrence_preset == "custom" || !draft.form.recurrence.is_empty() {
                fields.push(FormField::TextLine {
                    id: "recurrence".into(),
                    label: "RRULE".into(),
                    value: draft.form.recurrence.clone(),
                    placeholder: "RRULE:FREQ=WEEKLY;BYDAY=MO,WE".into(),
                    secret: false,
                    read_only: locked,
                    suggestions: rrule_suggestions,
                });
            }
            if draft.is_recurring_event {
                fields.push(FormField::Select {
                    id: "scope".into(),
                    label: "APPLY TO".into(),
                    selected_value: draft.form.scope.as_str().into(),
                    options: vec![
                        SelectOption { value: "this".into(), label: "This event".into(), detail: None },
                        SelectOption { value: "following".into(), label: "This & following".into(), detail: None },
                        SelectOption { value: "all".into(), label: "All events".into(), detail: None },
                    ],
                });
            }
            fields.push(FormField::Select {
                id: "busy".into(),
                label: "SHOW AS".into(),
                selected_value: if draft.form.busy { "busy" } else { "free" }.into(),
                options: vec![
                    SelectOption { value: "busy".into(), label: "Busy".into(), detail: None },
                    SelectOption { value: "free".into(), label: "Free".into(), detail: None },
                ],
            });
            fields.push(FormField::Select {
                id: "visibility".into(),
                label: "VISIBILITY".into(),
                selected_value: draft.form.visibility.clone(),
                options: vec![
                    SelectOption { value: "default".into(), label: "Default".into(), detail: None },
                    SelectOption { value: "public".into(), label: "Public".into(), detail: None },
                    SelectOption { value: "private".into(), label: "Private".into(), detail: None },
                    SelectOption { value: "confidential".into(), label: "Confidential".into(), detail: None },
                ],
            });
            fields.push(FormField::TextLine {
                id: "reminders".into(),
                label: "REMINDERS".into(),
                value: draft.form.reminders.clone(),
                placeholder: "default or popup:10,email:60".into(),
                secret: false,
                read_only: locked,
                suggestions: rem_suggestions,
            });
            if draft.form.has_guests() || is_edit {
                fields.push(FormField::Toggle {
                    id: "notify".into(),
                    label: "NOTIFY GUESTS".into(),
                    checked: draft.form.notify,
                    detail: Some("Send email invites/updates".into()),
                    read_only: locked,
                });
                fields.push(FormField::Toggle {
                    id: "guests_can_modify".into(),
                    label: "GUESTS MODIFY".into(),
                    checked: draft.form.guests_can_modify,
                    detail: None,
                    read_only: locked,
                });
                fields.push(FormField::Toggle {
                    id: "guests_can_invite".into(),
                    label: "GUESTS INVITE".into(),
                    checked: draft.form.guests_can_invite,
                    detail: None,
                    read_only: locked,
                });
                fields.push(FormField::Toggle {
                    id: "guests_can_see_other_guests".into(),
                    label: "SEE GUESTS".into(),
                    checked: draft.form.guests_can_see_other_guests,
                    detail: None,
                    read_only: locked,
                });
            }

            let mut bricks = vec![Brick::Header {
                eyebrow: Some("DRAFT".into()),
                title: title.clone(),
                stats: vec![
                    InlineStat {
                        label: "state".into(),
                        value: draft.lifecycle.label().into(),
                        tone: match draft.lifecycle {
                            CalendarDraftLifecycle::Conflict | CalendarDraftLifecycle::Failed => {
                                Tone::Alert
                            }
                            CalendarDraftLifecycle::Saving => Tone::Strong,
                            _ => Tone::Neutral,
                        },
                    },
                    InlineStat {
                        label: "rev".into(),
                        value: format!("r{}", draft.revision),
                        tone: Tone::Neutral,
                    },
                ],
            }];

            if let Some(err) = validation_error.as_deref().or(draft.last_error.as_deref()) {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: err.to_string(),
                }]));
            }
            bricks.push(Brick::Form(fields));
            bricks.push(Brick::Editor {
                label: "Description / Notes".into(),
                content: notes.current().clone(),
                placeholder: "Add description, agenda, or links…".into(),
                status: if draft.pending_zone_conversion {
                    "converting time zone…".into()
                } else if draft.lifecycle == CalendarDraftLifecycle::Saving {
                    "saving…".into()
                } else if draft.lifecycle == CalendarDraftLifecycle::Saved {
                    "saved".into()
                } else if *dirty {
                    "unsaved local changes".into()
                } else {
                    "saved locally".into()
                },
                can_undo: !locked && notes.can_undo(),
                can_redo: !locked && notes.can_redo(),
                presentation: crate::EditorPresentation::Card,
                syntax: crate::EditorSyntax::Plain,
                style_spans: Vec::new(),
                read_only: locked,
                error: None,
                restored_selection: None,
                restored_selection_epoch: 0,
            });

            let save_label = if draft.form.notify && draft.form.has_guests() {
                "Save & Notify"
            } else {
                "Save Event"
            };
            let mut actions = vec![
                PanelAction::new("cal_draft.save", save_label)
                    .shortcut("⌘⏎")
                    .tone(Tone::Strong)
                    .enabled(
                        !draft.pending_zone_conversion
                            && matches!(
                                draft.lifecycle,
                                CalendarDraftLifecycle::Draft | CalendarDraftLifecycle::Failed
                            ),
                    ),
                PanelAction::new("cal_draft.find_time", "Find a Time")
                    .shortcut("f")
                    .enabled(!locked),
                PanelAction::new("cal_draft.discard", "Discard")
                    .shortcut("⌘⌫")
                    .tone(Tone::Alert),
            ];
            if draft.lifecycle == CalendarDraftLifecycle::Conflict {
                actions.push(
                    PanelAction::new("cal_draft.review_latest", "Review Latest")
                        .shortcut("r")
                        .tone(Tone::Strong),
                );
                actions.push(PanelAction::new("cal_draft.reload_latest", "Reload Server"));
                actions.push(PanelAction::new(
                    "cal_draft.dismiss_error",
                    "Rebase & Edit",
                ));
            } else if draft.lifecycle == CalendarDraftLifecycle::Failed {
                if draft.can_retry_op && draft.last_op_id.is_some() {
                    actions.push(
                        PanelAction::new("cal_draft.retry", "Retry")
                            .shortcut("r")
                            .tone(Tone::Strong),
                    );
                }
                actions.push(PanelAction::new("cal_draft.dismiss_error", "Dismiss Error"));
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Event Draft".into(),
                eyebrow: "DRAFT".into(),
                title,
                about: format!(
                    "Calendar draft id={} rev={} state={} event={:?}",
                    draft.id,
                    draft.revision,
                    draft.lifecycle.as_str(),
                    draft.event_id
                ),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "load_calendar_draft".into(),
                    sql: format!(
                        "SELECT id, source_id, event_id, revision, state FROM calendar_drafts WHERE id = '{}';",
                        sql_escape(&draft.id)
                    ),
                    rows_returned: 1,
                }],
                supports_local_undo: !locked,
                is_editable: !locked,
                custom_panel_generation: 0,
            }
        }
        PanelState::CalendarAvailability {
            draft_id,
            request_id,
            date,
            window_start_min,
            window_end_min,
            duration_mins,
            zone,
            selected_start_min,
        } => {
            let draft = store.calendar.drafts.iter().find(|d| d.id == *draft_id);
            let avail = current_availability(store, draft_id, request_id.as_deref());
            let loading = avail.is_some_and(|a| a.state == "pending");
            let stale = match (avail, draft) {
                (Some(a), Some(d)) => is_availability_stale(
                    a,
                    d,
                    date,
                    *window_start_min,
                    *window_end_min,
                    zone,
                    store.calendar.now_ms,
                ),
                _ => true,
            };
            let tracks = avail.map(|a| a.tracks.clone()).unwrap_or_default();
            let (suggestions, overlap_warnings, coverage_summary) = if tracks.is_empty() {
                (
                    Vec::new(),
                    Vec::new(),
                    if loading {
                        "Checking Google FreeBusy…".into()
                    } else {
                        "Press Check Availability to query Google FreeBusy".into()
                    },
                )
            } else {
                compute_availability_suggestions(
                    &tracks,
                    *window_start_min,
                    *window_end_min,
                    *duration_mins,
                    *selected_start_min,
                )
            };

            let tracks_model = TimeTracksModel {
                date: date.clone(),
                window_start_min: *window_start_min,
                window_end_min: *window_end_min,
                selected_start_min: *selected_start_min,
                duration_mins: *duration_mins,
                display_zone: zone.clone(),
                coverage_summary: coverage_summary.clone(),
                overlap_warnings,
                stale,
                loading,
                tracks,
                suggestions,
            };

            let fields = vec![
                FormField::TextLine {
                    id: "avail_date".into(),
                    label: "DATE".into(),
                    value: date.clone(),
                    placeholder: "YYYY-MM-DD".into(),
                    secret: false,
                    read_only: false,
                    suggestions: Vec::new(),
                },
                FormField::Select {
                    id: "avail_duration".into(),
                    label: "LENGTH".into(),
                    selected_value: duration_mins.to_string(),
                    options: vec![
                        SelectOption { value: "15".into(), label: "15m".into(), detail: None },
                        SelectOption { value: "30".into(), label: "30m".into(), detail: None },
                        SelectOption { value: "45".into(), label: "45m".into(), detail: None },
                        SelectOption { value: "60".into(), label: "60m".into(), detail: None },
                        SelectOption { value: "90".into(), label: "90m".into(), detail: None },
                        SelectOption { value: "120".into(), label: "2h".into(), detail: None },
                    ],
                },
                FormField::TextLine {
                    id: "avail_window".into(),
                    label: "HOURS".into(),
                    value: format!("{}-{}", format_hm(*window_start_min), format_hm(*window_end_min)),
                    placeholder: "09:00-17:00".into(),
                    secret: false,
                    read_only: false,
                    suggestions: vec!["08:00-18:00".into(), "09:00-17:00".into(), "10:00-19:00".into()],
                },
                FormField::TextLine {
                    id: "avail_zone".into(),
                    label: "TIME ZONE".into(),
                    value: zone.clone(),
                    placeholder: "Europe/Berlin".into(),
                    secret: false,
                    read_only: false,
                    suggestions: COMMON_TIMEZONES.iter().map(|s| (*s).into()).collect(),
                },
            ];

            let mut bricks = vec![
                Brick::Header {
                    eyebrow: Some("FIND A TIME".into()),
                    title: format!("find a time · {date}"),
                    stats: vec![InlineStat {
                        label: "status".into(),
                        value: if loading {
                            "checking…".into()
                        } else if stale {
                            "recheck needed".into()
                        } else {
                            "fresh".into()
                        },
                        tone: if stale && !loading {
                            Tone::Strong
                        } else {
                            Tone::Neutral
                        },
                    }],
                },
                Brick::Form(fields),
            ];
            if let Some(err) = avail.and_then(|a| a.last_error.as_deref()) {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: err.to_string(),
                }]));
            }
            bricks.push(Brick::TimeTracks(tracks_model));

            let actions = vec![
                PanelAction::new("avail.check", "Check Availability")
                    .shortcut("r")
                    .tone(if stale { Tone::Strong } else { Tone::Neutral }),
                PanelAction::new("avail.use_time", "Use This Time")
                    .shortcut("⌘⏎")
                    .tone(if !stale && !loading {
                        Tone::Strong
                    } else {
                        Tone::Neutral
                    })
                    .enabled(!stale && !loading && draft.is_some()),
                PanelAction::new("avail.prev_day", "Prev Day").shortcut("["),
                PanelAction::new("avail.next_day", "Next Day").shortcut("]"),
            ];

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Find a Time".into(),
                eyebrow: "AVAILABILITY".into(),
                title: format!("find a time · {date}"),
                about: format!(
                    "Find a Time draft={draft_id} date={date} {}-{} ({duration_mins}m {zone}) stale={stale} summary='{coverage_summary}'",
                    format_hm(*window_start_min),
                    format_hm(*window_end_min),
                ),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "availability_results".into(),
                    sql: format!(
                        "SELECT id, state, checked_at, last_error FROM calendar_availability WHERE draft_id = '{}' ORDER BY checked_at DESC LIMIT 1;",
                        sql_escape(draft_id)
                    ),
                    rows_returned: usize::from(avail.is_some()),
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::CalendarSources { list } => {
            let (rows, tags) = sources_list_source(store);
            let vm = list.project(&rows, &tags);
            let vis_count = store.calendar.sources.iter().filter(|s| s.visible).count();
            let has_rows = !vm.rows.is_empty();
            let actions = vec![
                PanelAction::new("sources.toggle_visible", "Toggle Visible")
                    .shortcut("⏎")
                    .tone(Tone::Strong)
                    .enabled(has_rows),
                PanelAction::new("sources.show_events", "Show Events")
                    .shortcut("e")
                    .enabled(has_rows),
                PanelAction::new("sources.new_event", "New Event Here")
                    .shortcut("c")
                    .enabled(has_rows),
                PanelAction::new("sources.sync", "Sync").shortcut("⇧R"),
                PanelAction::new("sources.accounts", "Accounts").shortcut("⇧A"),
            ];
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Calendars".into(),
                eyebrow: "CALENDAR".into(),
                title: "calendars".into(),
                about: format!(
                    "{}/{} Google calendar(s) visible",
                    vis_count,
                    store.calendar.sources.len()
                ),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("CALENDAR".into()),
                        title: "calendars".into(),
                        stats: vec![InlineStat {
                            label: "visible".into(),
                            value: format!("{}/{}", vis_count, store.calendar.sources.len()),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::ListView(vm),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "list_calendar_sources".into(),
                    sql: "SELECT id, account_id, title, access_role, time_zone, supports_meet, visible FROM calendar_sources WHERE active = 1 ORDER BY is_primary DESC, title ASC;".into(),
                    rows_returned: store.calendar.sources.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        _ => empty_panel_view(panel, "Calendar"),
    }
}

// =============================================================================
// Form Field Mutations (`set_form_field`, `select_form_option`, `toggle_form_field`)
// =============================================================================

pub(super) fn set_form_field(state: &mut PanelState, field_id: &str, value: String) -> bool {
    match state {
        PanelState::CalendarDraft {
            draft,
            dirty,
            validation_error,
            restore_state,
            ..
        } => {
            if *restore_state != super::DraftRestoreState::Ready || draft.is_locked() {
                return false;
            }
            *validation_error = None;
            let changed = match field_id {
                "title" => {
                    draft.form.title = value;
                    true
                }
                "start" => {
                    draft.form.start = value;
                    true
                }
                "end" => {
                    draft.form.end = value;
                    true
                }
                "zone" => {
                    draft.form.zone = value;
                    true
                }
                "guests" => {
                    let had_guests = draft.form.has_guests();
                    draft.form.guests = value;
                    if !had_guests && draft.form.has_guests() {
                        draft.form.notify = true;
                    }
                    true
                }
                "location" => {
                    draft.form.location = value;
                    true
                }
                "recurrence" => {
                    draft.form.recurrence = value;
                    draft.form.recurrence_preset =
                        classify_recurrence_preset(&draft.form.recurrence).to_string();
                    true
                }
                "reminders" => {
                    draft.form.reminders = value;
                    true
                }
                _ => false,
            };
            if changed {
                *dirty = true;
            }
            changed
        }
        PanelState::CalendarAvailability {
            date,
            window_start_min,
            window_end_min,
            zone,
            selected_start_min,
            duration_mins,
            ..
        } => match field_id {
            "avail_date" => {
                *date = value;
                true
            }
            "avail_window" => {
                if let Some((s, e)) = value.split_once('-')
                    && let (Some(sm), Some(em)) = (parse_hm(s), parse_hm(e))
                    && em > sm
                {
                    *window_start_min = sm;
                    *window_end_min = em;
                    let max_start = em.saturating_sub(*duration_mins).max(sm);
                    *selected_start_min = (*selected_start_min).clamp(sm, max_start);
                    return true;
                }
                false
            }
            "avail_zone" => {
                *zone = value;
                true
            }
            _ => false,
        },
        _ => false,
    }
}

pub(super) fn select_form_option(state: &mut PanelState, field_id: &str, value: &str) -> bool {
    match state {
        PanelState::CalendarEvent { delete_scope, .. } if field_id == "delete_scope" => {
            *delete_scope = RecurrenceScope::from_str_lossy(value);
            true
        }
        PanelState::CalendarDraft {
            draft,
            dirty,
            validation_error,
            restore_state,
            ..
        } => {
            if *restore_state != super::DraftRestoreState::Ready || draft.is_locked() {
                return false;
            }
            *validation_error = None;
            let changed = match field_id {
                "source_id" if draft.event_id.is_none() => {
                    draft.form.source_id = value.to_string();
                    true
                }
                "recurrence_preset" => {
                    draft.form.recurrence_preset = value.to_string();
                    draft.form.recurrence = recurrence_for_preset(value, &draft.form.recurrence);
                    true
                }
                "scope" => {
                    draft.form.scope = RecurrenceScope::from_str_lossy(value);
                    true
                }
                "busy" => {
                    draft.form.busy = value != "free";
                    true
                }
                "visibility" => {
                    draft.form.visibility = value.to_string();
                    true
                }
                _ => false,
            };
            if changed {
                *dirty = true;
            }
            changed
        }
        PanelState::CalendarAvailability {
            duration_mins,
            window_start_min,
            window_end_min,
            selected_start_min,
            ..
        } if field_id == "avail_duration" => {
            if let Ok(mins) = value.parse::<u16>() {
                let dur = mins.clamp(15, 480);
                *duration_mins = dur;
                // Keep selected start unless the longer meeting needs to shift earlier to fit window.
                let max_start = window_end_min.saturating_sub(dur).max(*window_start_min);
                if *selected_start_min > max_start {
                    *selected_start_min = (max_start / 15) * 15;
                }
                return true;
            }
            false
        }
        _ => false,
    }
}

pub(super) fn toggle_form_field(state: &mut PanelState, field_id: &str) -> bool {
    match state {
        PanelState::CalendarEvent { delete_notify, .. } if field_id == "delete_notify" => {
            *delete_notify = !*delete_notify;
            true
        }
        PanelState::CalendarDraft {
            draft,
            dirty,
            validation_error,
            restore_state,
            ..
        } => {
            if *restore_state != super::DraftRestoreState::Ready || draft.is_locked() {
                return false;
            }
            *validation_error = None;
            let changed = match field_id {
                "all_day" => {
                    draft.form.all_day = !draft.form.all_day;
                    if draft.form.all_day {
                        if let Some(sd) = CivilDate::parse(&draft.form.start) {
                            draft.form.start = sd.format();
                            draft.form.end = sd.add_days(1).format();
                        }
                    } else if let Some(sd) = CivilDate::parse(&draft.form.start) {
                        draft.form.start = format!("{}T09:00", sd.format());
                        draft.form.end = format!("{}T10:00", sd.format());
                    }
                    true
                }
                "meet" => {
                    draft.form.meet = !draft.form.meet;
                    true
                }
                "notify" => {
                    draft.form.notify = !draft.form.notify;
                    true
                }
                "guests_can_modify" => {
                    draft.form.guests_can_modify = !draft.form.guests_can_modify;
                    true
                }
                "guests_can_invite" => {
                    draft.form.guests_can_invite = !draft.form.guests_can_invite;
                    true
                }
                "guests_can_see_other_guests" => {
                    draft.form.guests_can_see_other_guests =
                        !draft.form.guests_can_see_other_guests;
                    true
                }
                _ => false,
            };
            if changed {
                *dirty = true;
            }
            changed
        }
        _ => false,
    }
}
