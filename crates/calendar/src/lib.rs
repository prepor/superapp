//! Superapp v2 Calendar backend engine (`superapp-calendar`).
//!
//! Provides:
//! - Unified `superapp.db` Calendar tables + FTS5 + declarative schema parity (`db`).
//! - Strict IANA time zone / DST validation, exclusive all-day dates, RRULE splits (`dates`).
//! - Safe HTML/plain-text event description -> `RichDoc` sanitizer (`html`).
//! - Provider-agnostic `CalendarProvider` trait (`provider`) + Google Calendar REST v3 (`google`).
//! - Asynchronous `CalendarEngine` runtime (`engine`) shared across macOS, Android Fold 8, and Agents.

pub mod dates;
pub mod db;
pub mod engine;
pub mod google;
pub mod html;
pub mod provider;

pub use dates::{
    DateTimeError, EventDisplayProjection, day_window_utc_bounds, generate_google_base32hex_id,
    local_system_zone, parse_all_day_range, parse_date_window_bounds_ms, parse_guests_csv,
    parse_iana_zone, parse_reminders_json, parse_user_datetime, prepare_following_split_rules,
    project_event_to_display_zone, summarize_recurrence, today_and_now_min,
};
pub use db::{
    CALENDAR_SCHEMA_VERSION, CalendarDb, CalendarDbError, CalendarDbResult, StoredEventRow,
    StoredPendingOp, StoredSourceRow, SyncStateRow, init_calendar_schema,
};
pub use engine::{CalendarEngine, CalendarEvent, CalendarSchedule};
pub use google::{
    GOOGLE_CALENDAR_API_BASE, GoogleCalendarProvider, MAX_FREEBUSY_CALENDARS_PER_BATCH,
    MAX_FREEBUSY_SPAN_DAYS, is_google_rate_limit_403, normalize_google_event,
    validate_production_calendar_api_base,
};
pub use html::{CALENDAR_DOC_VERSION, parse_event_description};
pub use provider::{
    CalendarProvider, ProviderBusyInterval, ProviderCalendar, ProviderError, ProviderEvent,
    ProviderFreeBusyCalendar, ProviderFreeBusyRequest, ProviderFreeBusyResponse, SendUpdates,
};
