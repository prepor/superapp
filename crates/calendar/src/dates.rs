//! Strict IANA time zone (`chrono-tz`), DST validation, exclusive all-day date handling,
//! recurrence (`RRULE`) helpers, and Google base32hex deterministic ID generation.

use std::str::FromStr;

use chrono::{DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use superapp_core::calendar_model::{CivilDate, format_hm};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum DateTimeError {
    #[error("Invalid IANA time zone `{0}`")]
    InvalidZone(String),
    #[error("Invalid date/time `{0}`: {1}")]
    InvalidFormat(String, String),
    #[error("Skipped DST local time `{input}` in `{zone}` (does not exist due to clock shift)")]
    SkippedDst { input: String, zone: String },
    #[error("Ambiguous DST local time `{input}` in `{zone}` (occurs twice: `{early}` and `{late}`; specify an explicit offset)")]
    AmbiguousDst {
        input: String,
        zone: String,
        early: String,
        late: String,
    },
    #[error("End time must be after start time")]
    EndBeforeStart,
    #[error("Unsupported recurring series for split: {0}")]
    UnsupportedRecurrenceSplit(String),
}

/// Returns the host system's IANA time zone validated against `chrono-tz`, falling back to `"UTC"`.
pub fn local_system_zone() -> String {
    if let Ok(raw) = iana_time_zone::get_timezone()
        && Tz::from_str(raw.trim()).is_ok()
    {
        return raw.trim().to_string();
    }
    "UTC".to_string()
}

/// Parses an IANA time zone identifier strictly (never silently falls back to UTC).
pub fn parse_iana_zone(raw: &str) -> Result<Tz, DateTimeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DateTimeError::InvalidZone(String::new()));
    }
    Tz::from_str(trimmed).map_err(|_| DateTimeError::InvalidZone(trimmed.to_string()))
}

/// Parses either an explicit RFC 3339 timestamp with offset (preserving the offset cleanly)
/// OR a naive local timestamp (`YYYY-MM-DDTHH:MM`, `YYYY-MM-DD HH:MM`, `YYYY-MM-DDTHH:MM:SS`)
/// evaluated strictly in `zone_name` (rejecting skipped and ambiguous DST wall times).
pub fn parse_user_datetime(input: &str, zone_name: &str) -> Result<DateTime<Utc>, DateTimeError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(DateTimeError::InvalidFormat(
            input.to_string(),
            "empty timestamp".into(),
        ));
    }
    // 1. Explicit RFC 3339 with offset (Z or ±HH:MM) — preserves unambiguous instant.
    if let Ok(fixed) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(fixed.with_timezone(&Utc));
    }

    let tz = parse_iana_zone(zone_name)?;
    let normalized = trimmed.replace(' ', "T");
    let naive = NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M"))
        .map_err(|e| DateTimeError::InvalidFormat(trimmed.to_string(), e.to_string()))?;

    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => Ok(dt.with_timezone(&Utc)),
        LocalResult::None => Err(DateTimeError::SkippedDst {
            input: trimmed.to_string(),
            zone: tz.name().to_string(),
        }),
        LocalResult::Ambiguous(early, late) => Err(DateTimeError::AmbiguousDst {
            input: trimmed.to_string(),
            zone: tz.name().to_string(),
            early: early.to_rfc3339(),
            late: late.to_rfc3339(),
        }),
    }
}

/// Parses an all-day start & exclusive end date (`YYYY-MM-DD`).
/// Returns `(start_date, end_date, start_ms, end_ms)`.
pub fn parse_all_day_range(
    start_str: &str,
    end_str: &str,
) -> Result<(String, String, i64, i64), DateTimeError> {
    let s_raw = start_str.trim().split('T').next().unwrap_or("").trim();
    let e_raw = end_str.trim().split('T').next().unwrap_or("").trim();
    let s_date = NaiveDate::parse_from_str(s_raw, "%Y-%m-%d")
        .map_err(|e| DateTimeError::InvalidFormat(start_str.to_string(), e.to_string()))?;
    let e_date = NaiveDate::parse_from_str(e_raw, "%Y-%m-%d")
        .map_err(|e| DateTimeError::InvalidFormat(end_str.to_string(), e.to_string()))?;
    if e_date <= s_date {
        return Err(DateTimeError::InvalidFormat(
            format!("{s_raw} .. {e_raw}"),
            "all-day end date is exclusive and must be after start date (e.g. next day for a 1-day event)"
                .into(),
        ));
    }
    let start_ms = s_date
        .and_hms_opt(0, 0, 0)
        .expect("midnight valid")
        .and_utc()
        .timestamp_millis();
    let end_ms = e_date
        .and_hms_opt(0, 0, 0)
        .expect("midnight valid")
        .and_utc()
        .timestamp_millis();
    Ok((
        s_date.format("%Y-%m-%d").to_string(),
        e_date.format("%Y-%m-%d").to_string(),
        start_ms,
        end_ms,
    ))
}

/// Validates and parses a `YYYY-MM-DD` civil date into UTC start/end bounds (inclusive of full UTC day ± 14h margin for range sync).
pub fn parse_date_window_bounds_ms(
    start_date: &str,
    end_date: &str,
) -> Result<(i64, i64), DateTimeError> {
    let s = NaiveDate::parse_from_str(start_date.trim(), "%Y-%m-%d")
        .map_err(|e| DateTimeError::InvalidFormat(start_date.to_string(), e.to_string()))?;
    let e = NaiveDate::parse_from_str(end_date.trim(), "%Y-%m-%d")
        .map_err(|e| DateTimeError::InvalidFormat(end_date.to_string(), e.to_string()))?;
    if e < s {
        return Err(DateTimeError::EndBeforeStart);
    }
    // Pad ±14 hours around civil bounds so every IANA time zone on Earth is safely covered.
    let start_dt = s
        .and_hms_opt(0, 0, 0)
        .expect("valid")
        .and_utc()
        - Duration::hours(14);
    let end_dt = (e + Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .expect("valid")
        .and_utc()
        + Duration::hours(14);
    Ok((start_dt.timestamp_millis(), end_dt.timestamp_millis()))
}

/// Projection of an event onto the user's current display time zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventDisplayProjection {
    pub start_date: String,
    pub end_date: String,
    pub start_min: u16,
    pub end_min: u16,
    pub time_label: String,
    pub when_label: String,
}

pub fn project_event_to_display_zone(
    start_ms: i64,
    end_ms: i64,
    all_day: bool,
    raw_start_date: &str,
    raw_end_date: &str,
    display_zone: &str,
) -> EventDisplayProjection {
    if all_day {
        let s_civil = CivilDate::parse(raw_start_date);
        let e_civil = CivilDate::parse(raw_end_date);
        let when_label = match (s_civil, e_civil) {
            (Some(s), Some(e)) => {
                let last = e.add_days(-1);
                if last <= s {
                    format!(
                        "{}, {} {} · All day",
                        s.weekday_short(),
                        s.day,
                        s.month_short()
                    )
                } else {
                    format!(
                        "{} {} – {} {} · All day",
                        s.day,
                        s.month_short(),
                        last.day,
                        last.month_short()
                    )
                }
            }
            _ => format!("{raw_start_date} – {raw_end_date} · All day"),
        };
        return EventDisplayProjection {
            start_date: raw_start_date.to_string(),
            end_date: raw_end_date.to_string(),
            start_min: 0,
            end_min: 1440,
            time_label: "All day".into(),
            when_label,
        };
    }

    let tz = parse_iana_zone(display_zone).unwrap_or(chrono_tz::UTC);
    let s_utc = DateTime::<Utc>::from_timestamp_millis(start_ms).unwrap_or_else(Utc::now);
    let e_utc = DateTime::<Utc>::from_timestamp_millis(end_ms.max(start_ms)).unwrap_or(s_utc);
    let s_loc = s_utc.with_timezone(&tz);
    let e_loc = e_utc.with_timezone(&tz);

    let start_date = s_loc.format("%Y-%m-%d").to_string();
    let end_date = e_loc.format("%Y-%m-%d").to_string();
    let start_min = (s_loc.hour() * 60 + s_loc.minute()).min(1439) as u16;
    let mut end_min = (e_loc.hour() * 60 + e_loc.minute()).min(1440) as u16;
    // Handle exact midnight ending on the next civil day (e.g. 23:00 -> 00:00 next day).
    let adj_end_date = if end_date > start_date && end_min == 0 {
        end_min = 1440;
        let prev = e_loc.date_naive() - Duration::days(1);
        prev.format("%Y-%m-%d").to_string()
    } else {
        end_date
    };

    let time_label = format!("{} – {}", format_hm(start_min), format_hm(end_min));
    let s_civil = CivilDate {
        year: s_loc.year(),
        month: s_loc.month(),
        day: s_loc.day(),
    };
    let when_label = if adj_end_date == start_date {
        format!(
            "{}, {} {} · {} ({})",
            s_civil.weekday_short(),
            s_civil.day,
            s_civil.month_short(),
            time_label,
            tz.name()
        )
    } else {
        format!(
            "{} {} {} – {} {} ({})",
            s_civil.weekday_short(),
            s_civil.day,
            s_civil.month_short(),
            adj_end_date,
            format_hm(end_min),
            tz.name()
        )
    };

    EventDisplayProjection {
        start_date,
        end_date: adj_end_date,
        start_min,
        end_min,
        time_label,
        when_label,
    }
}

/// Returns today's date (`YYYY-MM-DD`) and current minute-of-day (`0..1440`) in `display_zone`.
pub fn today_and_now_min(now_ms: i64, display_zone: &str) -> (String, u16) {
    let tz = parse_iana_zone(display_zone).unwrap_or(chrono_tz::UTC);
    let dt = DateTime::<Utc>::from_timestamp_millis(now_ms)
        .unwrap_or_else(Utc::now)
        .with_timezone(&tz);
    let date = dt.format("%Y-%m-%d").to_string();
    let min = (dt.hour() * 60 + dt.minute()).min(1439) as u16;
    (date, min)
}

/// Converts a Find-a-Time day + `[window_start_min, window_end_min]` in `zone_name` to UTC bounds.
/// Gracefully handles DST transitions by stepping forward/backward cleanly when midnight/endpoints fall on a shift.
pub fn day_window_utc_bounds(
    date_str: &str,
    window_start_min: u16,
    window_end_min: u16,
    zone_name: &str,
) -> Result<(DateTime<Utc>, DateTime<Utc>), DateTimeError> {
    let tz = parse_iana_zone(zone_name)?;
    let d = NaiveDate::parse_from_str(date_str.trim(), "%Y-%m-%d")
        .map_err(|e| DateTimeError::InvalidFormat(date_str.to_string(), e.to_string()))?;
    let start_m = window_start_min.min(1439);
    let end_m = window_end_min.clamp(start_m.saturating_add(15), 1440);

    let start_naive = d.and_time(
        NaiveTime::from_hms_opt((start_m / 60) as u32, (start_m % 60) as u32, 0)
            .expect("valid time"),
    );
    let end_naive = if end_m >= 1440 {
        (d + Duration::days(1))
            .and_hms_opt(0, 0, 0)
            .expect("valid midnight")
    } else {
        d.and_time(
            NaiveTime::from_hms_opt((end_m / 60) as u32, (end_m % 60) as u32, 0)
                .expect("valid time"),
        )
    };

    let start_utc = resolve_local_lenient(&tz, start_naive);
    let end_utc = resolve_local_lenient(&tz, end_naive);
    if end_utc <= start_utc {
        return Err(DateTimeError::EndBeforeStart);
    }
    Ok((start_utc, end_utc))
}

fn resolve_local_lenient(tz: &Tz, naive: NaiveDateTime) -> DateTime<Utc> {
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => dt.with_timezone(&Utc),
        LocalResult::Ambiguous(early, _) => early.with_timezone(&Utc),
        LocalResult::None => {
            // Skipped DST hour: advance by 1 hour to the first valid wall instant.
            match tz.from_local_datetime(&(naive + Duration::hours(1))) {
                LocalResult::Single(dt) => dt.with_timezone(&Utc),
                LocalResult::Ambiguous(early, _) => early.with_timezone(&Utc),
                LocalResult::None => naive.and_utc(),
            }
        }
    }
}

/// Clips a UTC busy interval `[start, end)` onto local day `date_str` in `tz`, returning minute bounds `[s, e]` in `0..=1440`.
pub fn utc_interval_to_day_minutes(
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    date_str: &str,
    tz: Tz,
) -> Option<(u16, u16)> {
    let d = NaiveDate::parse_from_str(date_str.trim(), "%Y-%m-%d").ok()?;
    let day_start = resolve_local_lenient(&tz, d.and_hms_opt(0, 0, 0)?);
    let day_end = resolve_local_lenient(&tz, (d + Duration::days(1)).and_hms_opt(0, 0, 0)?);

    let clamped_s = start.max(day_start);
    let clamped_e = end.min(day_end);
    if clamped_e <= clamped_s {
        return None;
    }

    let s_loc = clamped_s.with_timezone(&tz);
    let e_loc = clamped_e.with_timezone(&tz);
    let s_min = if clamped_s <= day_start {
        0
    } else {
        (s_loc.hour() * 60 + s_loc.minute()).min(1439) as u16
    };
    let e_min = if clamped_e >= day_end {
        1440
    } else {
        (e_loc.hour() * 60 + e_loc.minute()).clamp(s_min.saturating_add(1) as u32, 1440) as u16
    };
    Some((s_min, e_min))
}

/// Validates and truncates a master event's recurrence rules for a `this & following` split.
/// Rejects multi-`RRULE` and `RDATE` rules with explicit guidance to use `Open in Google`.
pub fn prepare_following_split_rules(
    master_rules: &[String],
    split_start_utc: DateTime<Utc>,
    all_day: bool,
    split_date: &str,
) -> Result<Vec<String>, DateTimeError> {
    let mut rrule_count = 0usize;
    for raw in master_rules {
        let up = raw.trim().to_ascii_uppercase();
        if up.starts_with("RDATE") {
            return Err(DateTimeError::UnsupportedRecurrenceSplit(
                "Series contains RDATE rules — use Open in Google to split safely.".into(),
            ));
        }
        if up.starts_with("RRULE:") {
            rrule_count += 1;
        }
    }
    if rrule_count == 0 {
        return Err(DateTimeError::UnsupportedRecurrenceSplit(
            "Master event has no RRULE to truncate.".into(),
        ));
    }
    if rrule_count > 1 {
        return Err(DateTimeError::UnsupportedRecurrenceSplit(
            "Series has multiple RRULE clauses — use Open in Google to split safely.".into(),
        ));
    }

    let until_token = if all_day {
        let d = NaiveDate::parse_from_str(split_date.trim(), "%Y-%m-%d")
            .map_err(|e| DateTimeError::InvalidFormat(split_date.to_string(), e.to_string()))?;
        let prev = d - Duration::days(1);
        format!("UNTIL={}", prev.format("%Y%m%d"))
    } else {
        let cutoff = split_start_utc - Duration::seconds(1);
        format!("UNTIL={}", cutoff.format("%Y%m%dT%H%M%SZ"))
    };

    let mut out = Vec::with_capacity(master_rules.len());
    for raw in master_rules {
        let trimmed = raw.trim();
        let up = trimmed.to_ascii_uppercase();
        if up.starts_with("RRULE:") {
            let body = &trimmed[6..];
            let mut parts: Vec<String> = body
                .split(';')
                .filter(|p| {
                    let k = p.split('=').next().unwrap_or("").trim().to_ascii_uppercase();
                    !k.is_empty() && k != "COUNT" && k != "UNTIL"
                })
                .map(|p| p.trim().to_string())
                .collect();
            parts.push(until_token.clone());
            out.push(format!("RRULE:{}", parts.join(";")));
        } else if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

/// Formats authoritative wall-clock ISO strings (`YYYY-MM-DDTHH:MM` or all-day `YYYY-MM-DD`) in
/// the event's own `event_tz` so editing an event while traveling never shifts it by display TZ.
pub fn format_event_wall_iso(
    start_ms: i64,
    end_ms: i64,
    event_tz: &str,
    all_day: bool,
    start_date: &str,
    end_date: &str,
) -> (String, String) {
    if all_day {
        return (start_date.to_string(), end_date.to_string());
    }
    let tz = parse_iana_zone(event_tz).unwrap_or(chrono_tz::UTC);
    let s_dt = DateTime::from_timestamp_millis(start_ms)
        .unwrap_or_else(|| DateTime::from_timestamp_millis(0).unwrap())
        .with_timezone(&tz);
    let e_dt = DateTime::from_timestamp_millis(end_ms)
        .unwrap_or_else(|| DateTime::from_timestamp_millis(0).unwrap())
        .with_timezone(&tz);
    (
        s_dt.format("%Y-%m-%dT%H:%M").to_string(),
        e_dt.format("%Y-%m-%dT%H:%M").to_string(),
    )
}

/// Formats an exact UTC instant as RFC 3339 with the offset of `zone_name`.
pub fn format_utc_in_zone_rfc3339(
    dt: DateTime<Utc>,
    zone_name: &str,
) -> Result<String, DateTimeError> {
    let tz = parse_iana_zone(zone_name)?;
    Ok(dt
        .with_timezone(&tz)
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
}

/// Converts a pair of local `YYYY-MM-DDTHH:MM` wall-clock timestamps from `from_zone` to `to_zone`
/// preserving exact UTC instants across DST transitions.
pub fn convert_local_range_between_zones(
    start_local: &str,
    end_local: &str,
    from_zone: &str,
    to_zone: &str,
) -> Result<(String, String), DateTimeError> {
    let from_tz = parse_iana_zone(from_zone)?;
    let to_tz = parse_iana_zone(to_zone)?;
    let s_utc = parse_user_datetime(start_local, from_tz.name())?;
    let e_utc = parse_user_datetime(end_local, from_tz.name())?;
    if e_utc <= s_utc {
        return Err(DateTimeError::EndBeforeStart);
    }
    Ok((
        s_utc.with_timezone(&to_tz).format("%Y-%m-%dT%H:%M").to_string(),
        e_utc.with_timezone(&to_tz).format("%Y-%m-%dT%H:%M").to_string(),
    ))
}

/// Strictly validates RFC 5545 recurrence lines (`RRULE:`, `EXDATE`, `RDATE`) BEFORE any remote
/// write or recurring-series truncation so malformed caller rules (e.g. `RRULE:FREQ=BOGUS`,
/// non-ASCII tokens like `BYDAY=☃`, out-of-range `BYHOUR=99`, duplicate keys, or invalid
/// `EXDATE:not-a-date`) fail locally without panicking or touching Google Calendar!
pub fn validate_recurrence_rules(rules: &[String]) -> Result<(), DateTimeError> {
    let mut rrule_count = 0usize;
    for raw in rules {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        // RFC 5545 recurrence syntax is strictly ASCII; reject non-ASCII upfront before any slicing!
        if !trimmed.is_ascii() {
            return Err(DateTimeError::InvalidFormat(
                trimmed.to_string(),
                "Recurrence rule must contain only ASCII characters".into(),
            ));
        }
        let up = trimmed.to_ascii_uppercase();
        if let Some(body) = up.strip_prefix("RRULE:") {
            rrule_count += 1;
            if rrule_count > 1 {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    "Multiple RRULE lines are not supported".into(),
                ));
            }
            if body.trim().is_empty() {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    "RRULE body cannot be empty".into(),
                ));
            }
            let mut freq: Option<&str> = None;
            let mut seen_keys = std::collections::HashSet::<&str>::new();
            let mut has_count = false;
            let mut has_until = false;
            let mut has_byday_ordinal = false;
            let mut has_byyearday = false;
            let mut has_byweekno = false;

            for part in body.split(';') {
                let part = part.trim();
                if part.is_empty() {
                    return Err(DateTimeError::InvalidFormat(
                        trimmed.to_string(),
                        "empty RRULE clause (trailing or consecutive ';')".into(),
                    ));
                }
                let Some((k, v)) = part.split_once('=') else {
                    return Err(DateTimeError::InvalidFormat(
                        trimmed.to_string(),
                        format!("invalid RRULE clause `{part}` (expected KEY=VALUE)"),
                    ));
                };
                let key = k.trim();
                let val = v.trim();
                if val.is_empty() {
                    return Err(DateTimeError::InvalidFormat(
                        trimmed.to_string(),
                        format!("empty value for RRULE key `{key}`"),
                    ));
                }
                if !seen_keys.insert(key) {
                    return Err(DateTimeError::InvalidFormat(
                        trimmed.to_string(),
                        format!("duplicate RRULE key `{key}`"),
                    ));
                }
                match key {
                    "FREQ" => {
                        if !matches!(val, "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY") {
                            return Err(DateTimeError::InvalidFormat(
                                trimmed.to_string(),
                                format!("unsupported RRULE FREQ `{val}`"),
                            ));
                        }
                        freq = Some(val);
                    }
                    "INTERVAL" => {
                        let n: u32 = val.parse().map_err(|_| {
                            DateTimeError::InvalidFormat(
                                trimmed.to_string(),
                                format!("invalid INTERVAL `{val}`"),
                            )
                        })?;
                        if !(1..=9999).contains(&n) {
                            return Err(DateTimeError::InvalidFormat(
                                trimmed.to_string(),
                                "INTERVAL must be between 1 and 9999".into(),
                            ));
                        }
                    }
                    "COUNT" => {
                        let n: u32 = val.parse().map_err(|_| {
                            DateTimeError::InvalidFormat(
                                trimmed.to_string(),
                                format!("invalid COUNT `{val}`"),
                            )
                        })?;
                        if !(1..=99999).contains(&n) {
                            return Err(DateTimeError::InvalidFormat(
                                trimmed.to_string(),
                                "COUNT must be between 1 and 99999".into(),
                            ));
                        }
                        has_count = true;
                    }
                    "UNTIL" => {
                        if !is_valid_ical_date_or_datetime(val, false) {
                            return Err(DateTimeError::InvalidFormat(
                                trimmed.to_string(),
                                format!("invalid UNTIL `{val}`"),
                            ));
                        }
                        has_until = true;
                    }
                    "BYDAY" => {
                        for tok in val.split(',') {
                            let tok = tok.trim();
                            if tok.len() < 2 || !tok.is_ascii() {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYDAY token `{tok}`"),
                                ));
                            }
                            let split_idx = tok.len() - 2;
                            let (Some(prefix), Some(day)) =
                                (tok.get(..split_idx), tok.get(split_idx..))
                            else {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYDAY token `{tok}`"),
                                ));
                            };
                            if !matches!(day, "MO" | "TU" | "WE" | "TH" | "FR" | "SA" | "SU") {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYDAY weekday `{tok}`"),
                                ));
                            }
                            if !prefix.is_empty() {
                                let ord: i32 = prefix.parse().map_err(|_| {
                                    DateTimeError::InvalidFormat(
                                        trimmed.to_string(),
                                        format!("invalid BYDAY ordinal `{tok}`"),
                                    )
                                })?;
                                if ord == 0 || !(-53..=53).contains(&ord) {
                                    return Err(DateTimeError::InvalidFormat(
                                        trimmed.to_string(),
                                        format!("BYDAY ordinal out of range `{tok}`"),
                                    ));
                                }
                                has_byday_ordinal = true;
                            }
                        }
                    }
                    "BYMONTH" => {
                        for tok in val.split(',') {
                            let m: u32 = tok.trim().parse().map_err(|_| {
                                DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYMONTH `{tok}`"),
                                )
                            })?;
                            if !(1..=12).contains(&m) {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("BYMONTH out of range `{tok}`"),
                                ));
                            }
                        }
                    }
                    "BYMONTHDAY" => {
                        for tok in val.split(',') {
                            let d: i32 = tok.trim().parse().map_err(|_| {
                                DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYMONTHDAY `{tok}`"),
                                )
                            })?;
                            if d == 0 || !(-31..=31).contains(&d) {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("BYMONTHDAY out of range `{tok}`"),
                                ));
                            }
                        }
                    }
                    "BYYEARDAY" => {
                        has_byyearday = true;
                        for tok in val.split(',') {
                            let d: i32 = tok.trim().parse().map_err(|_| {
                                DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYYEARDAY `{tok}`"),
                                )
                            })?;
                            if d == 0 || !(-366..=366).contains(&d) {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("BYYEARDAY out of range `{tok}`"),
                                ));
                            }
                        }
                    }
                    "BYWEEKNO" => {
                        has_byweekno = true;
                        for tok in val.split(',') {
                            let w: i32 = tok.trim().parse().map_err(|_| {
                                DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYWEEKNO `{tok}`"),
                                )
                            })?;
                            if w == 0 || !(-53..=53).contains(&w) {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("BYWEEKNO out of range `{tok}`"),
                                ));
                            }
                        }
                    }
                    "BYSETPOS" => {
                        for tok in val.split(',') {
                            let p: i32 = tok.trim().parse().map_err(|_| {
                                DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYSETPOS `{tok}`"),
                                )
                            })?;
                            if p == 0 || !(-366..=366).contains(&p) {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("BYSETPOS out of range `{tok}`"),
                                ));
                            }
                        }
                    }
                    "BYHOUR" => {
                        for tok in val.split(',') {
                            let h: u32 = tok.trim().parse().map_err(|_| {
                                DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYHOUR `{tok}`"),
                                )
                            })?;
                            if h > 23 {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("BYHOUR out of range `{tok}` (0..=23)"),
                                ));
                            }
                        }
                    }
                    "BYMINUTE" => {
                        for tok in val.split(',') {
                            let m: u32 = tok.trim().parse().map_err(|_| {
                                DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYMINUTE `{tok}`"),
                                )
                            })?;
                            if m > 59 {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("BYMINUTE out of range `{tok}` (0..=59)"),
                                ));
                            }
                        }
                    }
                    "BYSECOND" => {
                        for tok in val.split(',') {
                            let s: u32 = tok.trim().parse().map_err(|_| {
                                DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("invalid BYSECOND `{tok}`"),
                                )
                            })?;
                            if s > 60 {
                                return Err(DateTimeError::InvalidFormat(
                                    trimmed.to_string(),
                                    format!("BYSECOND out of range `{tok}` (0..=60)"),
                                ));
                            }
                        }
                    }
                    "WKST" => {
                        if !matches!(val, "MO" | "TU" | "WE" | "TH" | "FR" | "SA" | "SU") {
                            return Err(DateTimeError::InvalidFormat(
                                trimmed.to_string(),
                                format!("invalid WKST `{val}`"),
                            ));
                        }
                    }
                    _ => {
                        return Err(DateTimeError::InvalidFormat(
                            trimmed.to_string(),
                            format!("unsupported RRULE key `{key}`"),
                        ));
                    }
                }
            }
            let Some(freq_val) = freq else {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    "RRULE must include FREQ".into(),
                ));
            };
            if has_count && has_until {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    "RRULE cannot specify both COUNT and UNTIL".into(),
                ));
            }
            if has_byday_ordinal && !matches!(freq_val, "MONTHLY" | "YEARLY") {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    "BYDAY numeric ordinal is only valid with MONTHLY or YEARLY FREQ".into(),
                ));
            }
            if has_byyearday && freq_val != "YEARLY" {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    "BYYEARDAY is only valid with YEARLY FREQ".into(),
                ));
            }
            if has_byweekno && freq_val != "YEARLY" {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    "BYWEEKNO is only valid with YEARLY FREQ".into(),
                ));
            }
        } else if up.starts_with("EXDATE") || up.starts_with("RDATE") {
            let Some((header_raw, values_raw)) = trimmed.split_once(':') else {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    "EXDATE/RDATE missing ':' separator".into(),
                ));
            };
            let mut header_parts = header_raw.split(';');
            let prop_name = header_parts
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_uppercase();
            if prop_name != "EXDATE" && prop_name != "RDATE" {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    format!("invalid recurrence property `{prop_name}`"),
                ));
            }
            let mut date_only = false;
            let mut has_tzid = false;
            for param in header_parts {
                let Some((pk, pv)) = param.split_once('=') else {
                    return Err(DateTimeError::InvalidFormat(
                        trimmed.to_string(),
                        format!("invalid {prop_name} parameter `{param}`"),
                    ));
                };
                let pk_up = pk.trim().to_ascii_uppercase();
                let pv_trim = pv.trim();
                match pk_up.as_str() {
                    "VALUE" => match pv_trim.to_ascii_uppercase().as_str() {
                        "DATE" => date_only = true,
                        "DATE-TIME" => date_only = false,
                        other => {
                            return Err(DateTimeError::InvalidFormat(
                                trimmed.to_string(),
                                format!("unsupported {prop_name} VALUE `{other}`"),
                            ));
                        }
                    },
                    "TZID" => {
                        parse_iana_zone(pv_trim)?;
                        has_tzid = true;
                    }
                    _ => {
                        return Err(DateTimeError::InvalidFormat(
                            trimmed.to_string(),
                            format!("unsupported {prop_name} parameter `{pk}`"),
                        ));
                    }
                }
            }
            if date_only && has_tzid {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    format!("{prop_name} cannot combine VALUE=DATE with TZID"),
                ));
            }
            let values_trim = values_raw.trim();
            if values_trim.is_empty() {
                return Err(DateTimeError::InvalidFormat(
                    trimmed.to_string(),
                    format!("{prop_name} value list cannot be empty"),
                ));
            }
            for tok in values_trim.split(',') {
                let tok_up = tok.trim().to_ascii_uppercase();
                if tok_up.is_empty() {
                    return Err(DateTimeError::InvalidFormat(
                        trimmed.to_string(),
                        format!("empty entry in {prop_name} list"),
                    ));
                }
                if date_only {
                    if tok_up.len() != 8 || NaiveDate::parse_from_str(&tok_up, "%Y%m%d").is_err() {
                        return Err(DateTimeError::InvalidFormat(
                            trimmed.to_string(),
                            format!("invalid {prop_name} DATE `{tok}`"),
                        ));
                    }
                } else if !is_valid_ical_date_or_datetime(&tok_up, has_tzid) {
                    return Err(DateTimeError::InvalidFormat(
                        trimmed.to_string(),
                        format!("invalid {prop_name} timestamp `{tok}`"),
                    ));
                }
            }
        } else {
            return Err(DateTimeError::InvalidFormat(
                trimmed.to_string(),
                "Recurrence rule must start with RRULE:, EXDATE, or RDATE".into(),
            ));
        }
    }
    Ok(())
}

fn is_valid_ical_date_or_datetime(val: &str, disallow_utc_z: bool) -> bool {
    if val.len() == 8 {
        return NaiveDate::parse_from_str(val, "%Y%m%d").is_ok();
    }
    if val.len() == 16 && !disallow_utc_z {
        return NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%SZ").is_ok();
    }
    if val.len() == 15 {
        return NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%S").is_ok();
    }
    false
}

/// Extracts `COUNT=<n>` from a master event's `RRULE:` clause if present.
pub fn extract_rrule_count(master_rules: &[String]) -> Option<u32> {
    for raw in master_rules {
        let trimmed = raw.trim();
        let up = trimmed.to_ascii_uppercase();
        if let Some(body) = up.strip_prefix("RRULE:") {
            for part in body.split(';') {
                if let Some((k, v)) = part.split_once('=')
                    && k.trim() == "COUNT"
                    && let Ok(n) = v.trim().parse::<u32>()
                {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// Rewrites `COUNT=<n>` on the replacement series after a `following` split so finite series keep
/// their exact total occurrence count. Returns `None` when `remaining <= 1` (single non-recurring
/// event, so omit `recurrence` on the replacement).
pub fn rewrite_rrule_with_remaining_count(
    master_rules: &[String],
    remaining: u32,
) -> Option<Vec<String>> {
    if remaining <= 1 {
        return None;
    }
    let mut out = Vec::with_capacity(master_rules.len());
    for raw in master_rules {
        let trimmed = raw.trim();
        let up = trimmed.to_ascii_uppercase();
        if up.starts_with("RRULE:") {
            let body = &trimmed[6..];
            let mut parts: Vec<String> = body
                .split(';')
                .filter(|p| {
                    let k = p.split('=').next().unwrap_or("").trim().to_ascii_uppercase();
                    !k.is_empty() && k != "COUNT"
                })
                .map(|p| p.trim().to_string())
                .collect();
            parts.push(format!("COUNT={remaining}"));
            out.push(format!("RRULE:{}", parts.join(";")));
        } else if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    Some(out)
}

/// Human-friendly short recurrence summary for Event detail display.
pub fn summarize_recurrence(rules: &[String]) -> String {
    let Some(rrule) = rules
        .iter()
        .find(|r| r.trim().to_ascii_uppercase().starts_with("RRULE:"))
    else {
        return String::new();
    };
    let body = rrule.trim()[6..].to_ascii_uppercase();
    let mut freq = "";
    let mut interval = "1";
    let mut byday = "";
    for part in body.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            match k.trim() {
                "FREQ" => freq = v.trim(),
                "INTERVAL" => interval = v.trim(),
                "BYDAY" => byday = v.trim(),
                _ => {}
            }
        }
    }
    let base = match (freq, interval) {
        ("DAILY", "1") => "Daily".to_string(),
        ("WEEKLY", "1") => "Weekly".to_string(),
        ("MONTHLY", "1") => "Monthly".to_string(),
        ("YEARLY", "1") => "Yearly".to_string(),
        ("DAILY", n) => format!("Every {n} days"),
        ("WEEKLY", n) => format!("Every {n} weeks"),
        ("MONTHLY", n) => format!("Every {n} months"),
        ("YEARLY", n) => format!("Every {n} years"),
        _ => rrule.trim().to_string(),
    };
    if byday.is_empty() {
        base
    } else {
        format!("{base} ({byday})")
    }
}

/// Generates a valid Google Calendar event ID using RFC 2938 base32hex lowercase (`[0-9a-v]`, 26 chars).
pub fn generate_google_base32hex_id() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789abcdefghijklmnopqrstuv";
    let bytes = *Uuid::now_v7().as_bytes();
    let mut out = String::with_capacity(26);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for b in bytes {
        acc = (acc << 8) | (b as u32);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((acc >> bits) & 0x1f) as usize;
            out.push(ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((acc << (5 - bits)) & 0x1f) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}

/// Parses comma-separated guests string (supporting `?email` for optional attendees).
pub fn parse_guests_csv(raw: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for part in raw.split([',', ';', '\n']) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (optional, rest) = if let Some(stripped) = trimmed.strip_prefix('?') {
            (true, stripped.trim())
        } else {
            (false, trimmed)
        };
        // Support `Name <email@domain>` as well as bare `email@domain`.
        let email = if let (Some(lt), Some(gt)) = (rest.find('<'), rest.rfind('>'))
            && lt < gt
        {
            rest[lt + 1..gt].trim()
        } else {
            rest
        };
        if email.contains('@') && !email.contains(char::is_whitespace) {
            let key = email.to_ascii_lowercase();
            if seen.insert(key.clone()) {
                out.push((key, optional));
            }
        }
    }
    out
}

/// Parses user reminders field (`"default"`, `"none"`, `"10m, 30m"`, `"popup:15, email:60"`)
/// into Google Calendar `reminders` JSON object.
pub fn parse_reminders_json(raw: &str) -> Result<serde_json::Value, DateTimeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return Ok(serde_json::json!({ "useDefault": true }));
    }
    if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("off") {
        return Ok(serde_json::json!({ "useDefault": false, "overrides": [] }));
    }

    let mut overrides = Vec::new();
    for token in trimmed.split([',', ';']) {
        let t = token.trim();
        if t.is_empty() {
            continue;
        }
        let (method, dur_str) = if let Some((m, rest)) = t.split_once(':') {
            let method = match m.trim().to_ascii_lowercase().as_str() {
                "email" => "email",
                "popup" => "popup",
                other => {
                    return Err(DateTimeError::InvalidFormat(
                        t.to_string(),
                        format!("unknown reminder method `{other}` (use popup or email)"),
                    ));
                }
            };
            (method, rest.trim())
        } else {
            ("popup", t)
        };

        let lower = dur_str.to_ascii_lowercase();
        let mins: i64 = if let Some(num) = lower.strip_suffix('d') {
            num.trim().parse::<i64>().map_err(|_| {
                DateTimeError::InvalidFormat(t.to_string(), "invalid day count".into())
            })? * 1440
        } else if let Some(num) = lower.strip_suffix('h') {
            num.trim().parse::<i64>().map_err(|_| {
                DateTimeError::InvalidFormat(t.to_string(), "invalid hour count".into())
            })? * 60
        } else {
            let num = lower
                .strip_suffix("min")
                .or_else(|| lower.strip_suffix('m'))
                .unwrap_or(&lower);
            num.trim().parse::<i64>().map_err(|_| {
                DateTimeError::InvalidFormat(t.to_string(), "invalid minute count".into())
            })?
        };

        if !(0..=40_320).contains(&mins) {
            return Err(DateTimeError::InvalidFormat(
                t.to_string(),
                "reminder minutes must be between 0 and 40320 (4 weeks)".into(),
            ));
        }
        overrides.push(serde_json::json!({
            "method": method,
            "minutes": mins,
        }));
    }

    if overrides.len() > 5 {
        return Err(DateTimeError::InvalidFormat(
            trimmed.to_string(),
            "Google Calendar allows at most 5 reminder overrides".into(),
        ));
    }

    Ok(serde_json::json!({
        "useDefault": false,
        "overrides": overrides,
    }))
}

pub fn format_reminders_summary(raw_event: &serde_json::Value) -> String {
    let Some(rem) = raw_event.get("reminders") else {
        return "default".into();
    };
    if rem.get("useDefault").and_then(|v| v.as_bool()) == Some(true) {
        return "default".into();
    }
    let Some(arr) = rem.get("overrides").and_then(|v| v.as_array()) else {
        return "none".into();
    };
    if arr.is_empty() {
        return "none".into();
    }
    let parts: Vec<String> = arr
        .iter()
        .filter_map(|o| {
            let m = o.get("method")?.as_str()?;
            let mins = o.get("minutes")?.as_i64()?;
            let dur = if mins >= 1440 && mins % 1440 == 0 {
                format!("{}d", mins / 1440)
            } else if mins >= 60 && mins % 60 == 0 {
                format!("{}h", mins / 60)
            } else {
                format!("{mins}m")
            };
            if m == "popup" {
                Some(dur)
            } else {
                Some(format!("{m}:{dur}"))
            }
        })
        .collect();
    if parts.is_empty() {
        "none".into()
    } else {
        parts.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dst_skipped_and_ambiguous_times_are_rejected_while_explicit_offsets_pass() {
        // Europe/Berlin 2026 spring-forward: Sunday 2026-03-29 02:00 -> 03:00
        let skipped = parse_user_datetime("2026-03-29T02:30", "Europe/Berlin");
        assert!(matches!(skipped, Err(DateTimeError::SkippedDst { .. })));

        // Europe/Berlin 2026 fall-back: Sunday 2026-10-25 03:00 -> 02:00
        let ambig = parse_user_datetime("2026-10-25T02:30", "Europe/Berlin");
        assert!(matches!(ambig, Err(DateTimeError::AmbiguousDst { .. })));

        // Explicit RFC 3339 offsets disambiguate cleanly.
        let early = parse_user_datetime("2026-10-25T02:30:00+02:00", "Europe/Berlin").unwrap();
        let late = parse_user_datetime("2026-10-25T02:30:00+01:00", "Europe/Berlin").unwrap();
        assert_eq!((late - early).num_minutes(), 60);

        // Normal local time parses accurately.
        let normal = parse_user_datetime("2026-06-15T10:00", "Europe/Berlin").unwrap();
        assert_eq!(normal.to_rfc3339(), "2026-06-15T08:00:00+00:00");
    }

    #[test]
    fn all_day_exclusive_bounds_and_following_split_validation() {
        assert!(parse_all_day_range("2026-06-15", "2026-06-15").is_err());
        let (s, e, sm, em) = parse_all_day_range("2026-06-15", "2026-06-16").unwrap();
        assert_eq!(s, "2026-06-15");
        assert_eq!(e, "2026-06-16");
        assert_eq!(em - sm, 86_400_000);

        // Single RRULE truncates cleanly.
        let split_at = parse_user_datetime("2026-06-22T10:00", "UTC").unwrap();
        let truncated = prepare_following_split_rules(
            &["RRULE:FREQ=WEEKLY;COUNT=10".into()],
            split_at,
            false,
            "2026-06-22",
        )
        .unwrap();
        assert_eq!(truncated, vec!["RRULE:FREQ=WEEKLY;UNTIL=20260622T095959Z"]);

        // Multi-RRULE and RDATE rejected cleanly.
        assert!(
            prepare_following_split_rules(
                &[
                    "RRULE:FREQ=WEEKLY".into(),
                    "RRULE:FREQ=MONTHLY".into()
                ],
                split_at,
                false,
                "2026-06-22",
            )
            .is_err()
        );
        assert!(
            prepare_following_split_rules(
                &[
                    "RRULE:FREQ=WEEKLY".into(),
                    "RDATE:20260625T100000Z".into()
                ],
                split_at,
                false,
                "2026-06-22",
            )
            .is_err()
        );
    }

    #[test]
    fn base32hex_id_and_guests_and_reminders() {
        let id = generate_google_base32hex_id();
        assert!(id.len() >= 5 && id.len() <= 1024);
        assert!(id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'v')));

        let guests = parse_guests_csv("Alice <alice@co.com>, ?bob@co.com, alice@co.com");
        assert_eq!(
            guests,
            vec![("alice@co.com".into(), false), ("bob@co.com".into(), true)]
        );

        let rem = parse_reminders_json("10m, email:1h").unwrap();
        assert_eq!(rem["useDefault"], false);
        assert_eq!(rem["overrides"].as_array().unwrap().len(), 2);
    }
}
