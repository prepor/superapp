//! Provider-agnostic Calendar trait (`CalendarProvider`) isolating Google Calendar v3
//! from storage and UI so CalDAV (Fastmail/iCloud) can plug in cleanly later.

use std::future::Future;
use std::pin::Pin;

use chrono::{DateTime, Utc};
use serde_json::Value;
use superapp_core::calendar_model::CalendarAccessRole;
use thiserror::Error;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendUpdates {
    All,
    ExternalOnly,
    None,
}

impl SendUpdates {
    pub fn as_google_query(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::ExternalOnly => "externalOnly",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("ETag conflict (412 Precondition Failed): {0}")]
    Conflict(String),
    #[error("Event ID already exists (409 Conflict): {0}")]
    AlreadyExists(String),
    #[error("Resource not found (404): {0}")]
    NotFound(String),
    #[error("Unauthorized (401): {0}")]
    Unauthorized(String),
    #[error("Forbidden (403): {0}")]
    Forbidden(String),
    #[error("Rate limited (retry after {retry_after_secs:?}s): {message}")]
    RateLimited {
        retry_after_secs: Option<u64>,
        message: String,
    },
    #[error("Bad request (400): {0}")]
    BadRequest(String),
    #[error("Network/transport error (outcome uncertain): {0}")]
    Network(String),
    #[error("Provider error: {0}")]
    Other(String),
}

impl ProviderError {
    pub fn is_uncertain_network(&self) -> bool {
        matches!(self, Self::Network(_))
    }

    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Network(_) | Self::RateLimited { .. })
    }
}

/// Normalized remote calendar entry returned by `list_calendars`.
#[derive(Clone, Debug)]
pub struct ProviderCalendar {
    pub remote_id: String,
    pub title: String,
    pub time_zone: String,
    pub access_role: CalendarAccessRole,
    pub is_primary: bool,
    pub supports_meet: bool,
}

/// Normalized event payload returned by a calendar provider.
#[derive(Clone, Debug)]
pub struct ProviderEvent {
    pub remote_id: String,
    pub ical_uid: String,
    pub recurring_event_id: Option<String>,
    pub title: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub start_date: String,
    pub end_date: String,
    pub all_day: bool,
    pub event_tz: String,
    pub location: String,
    pub description_raw: String,
    pub organizer_email: String,
    pub organizer_name: String,
    pub attendees_json: String,
    pub guests_search: String,
    pub self_response: String,
    pub status: String,
    pub event_type: String,
    pub visibility: String,
    pub transparency: String,
    pub video_url: Option<String>,
    pub video_provider: Option<String>,
    pub html_link: Option<String>,
    pub etag: String,
    pub raw_json: String,
}

#[derive(Clone, Debug)]
pub struct ProviderFreeBusyRequest {
    pub time_min: DateTime<Utc>,
    pub time_max: DateTime<Utc>,
    pub time_zone: String,
    pub calendar_ids: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ProviderBusyInterval {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

#[derive(Clone, Debug, Default)]
pub struct ProviderFreeBusyCalendar {
    pub busy: Vec<ProviderBusyInterval>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ProviderFreeBusyResponse {
    pub calendars: std::collections::HashMap<String, ProviderFreeBusyCalendar>,
}

pub trait CalendarProvider: Send + Sync {
    fn list_calendars<'a>(
        &'a self,
        access_token: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ProviderCalendar>, ProviderError>>;

    fn list_events_window<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        account_email: &'a str,
        time_min: DateTime<Utc>,
        time_max: DateTime<Utc>,
    ) -> BoxFuture<'a, Result<Vec<ProviderEvent>, ProviderError>>;

    fn get_event<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        event_remote_id: &'a str,
        account_email: &'a str,
        default_tz: &'a str,
    ) -> BoxFuture<'a, Result<ProviderEvent, ProviderError>>;

    #[allow(clippy::too_many_arguments)]
    fn list_instances<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        master_remote_id: &'a str,
        account_email: &'a str,
        default_tz: &'a str,
        time_min: Option<DateTime<Utc>>,
        time_max: Option<DateTime<Utc>>,
        show_deleted: bool,
    ) -> BoxFuture<'a, Result<Vec<ProviderEvent>, ProviderError>>;

    #[allow(clippy::too_many_arguments)]
    fn create_event<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        account_email: &'a str,
        default_tz: &'a str,
        body: &'a Value,
        send_updates: SendUpdates,
        with_conference: bool,
    ) -> BoxFuture<'a, Result<ProviderEvent, ProviderError>>;

    #[allow(clippy::too_many_arguments)]
    fn patch_event<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        event_remote_id: &'a str,
        account_email: &'a str,
        default_tz: &'a str,
        if_match_etag: Option<&'a str>,
        body: &'a Value,
        send_updates: SendUpdates,
        with_conference: bool,
    ) -> BoxFuture<'a, Result<ProviderEvent, ProviderError>>;

    fn delete_event<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        event_remote_id: &'a str,
        if_match_etag: Option<&'a str>,
        send_updates: SendUpdates,
    ) -> BoxFuture<'a, Result<(), ProviderError>>;

    fn free_busy<'a>(
        &'a self,
        access_token: &'a str,
        req: &'a ProviderFreeBusyRequest,
    ) -> BoxFuture<'a, Result<ProviderFreeBusyResponse, ProviderError>>;
}
