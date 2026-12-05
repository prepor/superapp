# Superapp v2 — Calendar App & Shared Accounts Specification

> **Status**: Draft awaiting approval before M1 implementation.
> **Companion docs**: [DESIGN.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/calendar/docs/DESIGN.md), [MAIL_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/calendar/docs/MAIL_SPEC.md), [AGENTS_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/calendar/docs/AGENTS_SPEC.md), [SYNC_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/calendar/docs/SYNC_SPEC.md), [TESTING.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/calendar/docs/TESTING.md).
> **References**: Superapp v1 Calendar (`main:docs/book/src/calendar.md`, `main:app/src/apps/calendar/`), Notion Calendar (Cron), and Vimcal.

---

## 1. Product Scope & Confirmed Decisions

### In Scope (v1 of Calendar)
- **Three Unified Views (Default = Time-Grid)**:
  1. **Time-Grid (`calendar.grid`, default launcher root `Calendar`)**: Monochrome spatial hour-by-hour grid inspired by Notion Calendar (1-day / N-day `1..=7` / 7-day Week), with pinned All-Day strip, deterministic side-by-side overlap packing, live Vermilion "now" line, keyboard navigation, and 15-minute snapped drag-to-create / move / resize.
  2. **Agenda / Timeline (`calendar.agenda`)**: Date-grouped chronological `ListView` starting at "now" (including in-progress events), with auto-extending range and day-scoped mode (`day:YYYY-MM-DD`) when opened from Month.
  3. **Month Grid (`calendar.month`)**: Monday-first 6-week grid (42 days) with dark Today badge, softened weekends/adjacent months, up to 3 padded event chips + `+N` overflow, multi-day spans, click day → Day Agenda, click event → Event Preview.
  - All three views share one live `@tag` + FTS5 filter when switching in place, with zero preset dropdowns or checkbox clutter.
- **Provider (Google Calendar v3 First, Trait-Backed for CalDAV)**:
  - Native **Google Calendar REST API v3** behind a clean `CalendarProvider` trait so CalDAV (Fastmail Calendar, iCloud) can plug in cleanly in a follow-up without touching UI, core state, or schema.
  - Multiple Google accounts unified seamlessly; cross-account copies of the same `iCalUID` stay distinct per source so edit/RSVP always targets an explicit account and writable calendar.
- **Shared `Accounts` App (`accounts.*`)**:
  - Lifts `mail.accounts` / `mail.account_setup` into a shared **Accounts** app powering both **Mail** and **Calendar** from one Google OAuth 2.0 PKCE identity and refresh grant (`secrets.vault` on macOS, Android Keystore on Fold 8).
  - Union-scope re-consent when enabling Calendar on an existing Gmail account; partial grants can never break working Mail access. Backward-compatible panel aliases keep `mail.accounts` / `mail.account_setup` working.
- **Full Event Lifecycle & Correct Google Semantics**:
  - Rich event reader (`RichDocument` sanitized HTML descriptions with clickable links and auto-linked URLs/emails, selectable prose).
  - Persistent local drafts in `superapp.db` with `LocalUndoStack`, local autocomplete (guests from cached events + non-spam Mail correspondents + accounts; recent locations; IANA timezones; recurrence & reminder presets) — no Google Contacts scope needed.
  - Strict IANA TZ + DST validation (`chrono-tz`), exclusive all-day end dates, `PATCH` preserving unexposed fields, ETag conflict detection & recovery, deterministic client event IDs for idempotent create retries, durable `calendar_pending_ops` queue, recurring scopes (`this` / `this & following` two-step split / `all`), explicit `Notify Guests` toggle, and attendee RSVP (`Yes` / `Maybe` / `No`).
- **Universal Video-Call Join (`v`) + Google Meet Creation**:
  - Detects conference URLs across Google Meet (`conferenceData` / `hangoutLink`), Zoom, Microsoft Teams, Jitsi, Webex, and Whereby from conference metadata, location, and description; surfaces a single 1-key **`Join Call`** action (`v`, working in Preview too).
  - Creates real Google Meet rooms via `conferenceData.createRequest` (`conferenceDataVersion=1`) on Meet-capable calendars; handles async `pending` status without ever inventing URLs.
- **Find a Time (`calendar.availability` — Multi-Account Google FreeBusy)**:
  - Joined scheduling panel opened beside `calendar.draft` (side-by-side on Desktop and Fold 8 Inner).
  - Queries `freebusy.query` for the draft's guests + all connected owned calendars (regardless of display visibility), with automatic fallback across connected Google accounts when one account lacks access to a guest.
  - Shared horizontal time-axis tracks (`You` + each guest), busy blocks with background-loaded hover/tap event details (private/unreadable stays `Busy`), striped unknown/error rows (*missing ≠ free*), 15-min snapped draggable selection spanning all rows, live overlap warnings, live duration resize, and 5-minute staleness guard before **`Use This Time`**.
- **Strictly Quiet UI**:
  - **No OS notifications** (macOS / Android) and **no ambient Bottom Action Bar meeting cue**. Reminders remain editable/synced Google Calendar event fields only.
- **Unified `superapp.db` + Agents Integration + Fold 8 Parity**:
  - Agents read all calendar tables directly via `sql_query` / `sql_schema` (no redundant read tools) and perform mutations through typed `AppActionSpec`s (`AutoRun` for local drafts / sync / availability; `AskApproval` for external creates, updates, commits, deletes, RSVPs, retries).
  - Full macOS GPUI Metal + Samsung Galaxy Fold 8 Cover (`1×4u`) & Inner (`2×4u`) parity at 60/120 FPS (including Overview zoom).

### Explicitly Out of Scope (v1 of Calendar)
- CalDAV / Fastmail Calendar / iCloud / read-only `.ics` URL subscriptions (clean `CalendarProvider` trait leaves room for v2).
- Secondary timezone ruler beside the Time-Grid.
- Vimcal-style "Share Availability" text snippet generator.
- Natural-language quick-add parser.
- Mail ↔ Calendar inline `.ics` invite RSVP inside `mail.thread`.
- OS local notifications or ambient "next meeting" status chrome.
- Editing Google special event types (`outOfOffice`, `focusTime`, `workingLocation`, `birthday`) or complex multi-`RRULE`/`RDATE` series splits (readable in-app with **`Open in Google Calendar`** fallback).
- E2EE replication of calendar caches or OAuth tokens (Google Calendar servers are the source of truth; credentials stay local; only lightweight UI prefs may use `app_prefs`).
- Dark mode (Superapp v2 is strictly monochrome light).

---

## 2. Workspace & Crate Architecture

`superapp-core` remains **100% pure, deterministic, zero-I/O Rust**. Shared Google identity and Calendar networking/persistence live in clean workspace crates consumed identically by macOS Desktop and Android JNI:

```text
crates/core                 Pure ShellState, AppRegistry, Universal Bricks (+ TimeGrid, MonthGrid,
                            TimeTracks, FormField::Toggle, ListRow section headers), Calendar &
                            Accounts models/panels/actions, Effects, headless tests
crates/storage              Unified `superapp.db` (WAL + FTS5), `SecretVault`, migrations,
                            read-only `sql_query` / `sql_schema` / SQL Explorer
crates/accounts             Shared Accounts `AppModule` + identity layer: `accounts` schema migration
                            (google_sub, granted_scopes, mail_enabled, calendar_enabled), Google
                            OAuth 2.0 PKCE loopback & Android Custom Tabs flow, union-scope consent,
                            serialized per-account access-token refresh over `CredentialStore`
crates/mail                 Mail `AppModule` (depends on `core`, `storage`, `accounts`; no longer
                            owns Google OAuth or `accounts` UI; exposes clean HTML->RichDoc helper
                            or shares extracted helper)
crates/calendar             Calendar `AppModule` + Engine: `CalendarProvider` trait, Google Calendar
                            v3 REST client, rolling range sync, `chrono-tz` TZ/DST & RRULE handling,
                            universal video-link extractor, persistent drafts, durable pending ops
                            + ETag conflict recovery, multi-account FreeBusy + event-detail loader
crates/calendar-test-support Dev-only deterministic mock Google Calendar v3 HTTP server (recurrence
                            expansion, ETags/412, async Meet, multi-account FreeBusy, 429 pacing)
crates/agents               Discovers Calendar & Accounts tables/actions automatically via AppRegistry
crates/desktop              macOS GPUI 0.2.2 + Metal: renders new spatial bricks, mounts Accounts &
                            Calendar engines, pointer drag/hover on TimeGrid & TimeTracks
crates/android-jni +        Fold 8 JNI bridge + Jetpack Compose: mounts identical engines, touch
android/                    drag/tap on TimeGrid, MonthGrid & TimeTracks, Fold Cover/Inner layouts
```

### Optimistic UI & Isolated Effects Flow
1. User mutations in `crates/core` emit typed `Effect::Calendar*` / `Effect::Account*` values into `EffectLog` (and update local draft/UI state immediately where safe; externally visible server mutations stay explicitly marked **`Pending`** until Google acknowledges).
2. Host shells (`desktop` / `android-jni`) drain effects to `CalendarEngine` / `AccountsEngine` background Tokio workers.
3. Background workers serialize SQLite writes, execute Google Calendar v3 HTTP requests with retry/backoff and ETag/idempotency guards, update `superapp.db`, and push lightweight `CalendarHydration` / `AccountsHydration` snapshots back to `core` + wake the UI thread (`smol::channel` on GPUI; revision callback on Android).
4. Unrecoverable or conflicting operations mark the `Effect` failed (surfacing an actionable **Global Alert** in the Bottom Action Bar and inspectable in `system.effects`) while preserving the local draft for deliberate recovery.

---

## 3. Universal Semantic UI Brick Extensions

Following [DESIGN.md §3](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/calendar/docs/DESIGN.md#L92-L105), we extend existing bricks minimally and add three reusable, axis-clean spatial bricks rendered natively in GPUI Metal (`ScaledSubtree`) and Jetpack Compose (guaranteeing **120 FPS Overview zoom** with zero WebViews):

### A. Minimal Extensions to Existing Bricks
1. **`ListRow` / `ProjectedRow` Section Headers**: Add optional `section_header: Option<String>` (rendered as a compact non-selectable monochrome date/group divider when adjacent rows change section). Reusable across `calendar.agenda`, Mail date grouping, and History.
2. **`FormField::Toggle`**:
   ```rust
   FormField::Toggle {
       id: String,
       label: String,
       checked: bool,
       detail: Option<String>,
       read_only: bool,
   }
   ```
   Reusable across Calendar drafts (`All-day`, `Google Meet`, `Notify Guests`, guest permissions), `Accounts` service switches (`Mail`, `Calendar`), and future Settings panels.
3. **`FormField::TextLine` Autocomplete Enhancement**: Preserve existing `suggestions: Vec<String>` and add token-aware insertion (for comma-separated guests preserving `?` optional prefix, IANA timezones, recent locations, recurrence/reminder presets) with `↑`/`↓`/`⏎`/`Tab` acceptance and `Esc` dismissal.

### B. New Reusable Spatial Bricks
1. **`Brick::TimeGrid(TimeGridModel)`** *(vertical time axis × horizontal day columns; reusable for Calendar, time-blocking, routines)*:
   - Header row: weekday + date per column (`Today` wears inverted `#111111` badge; weekends softly muted `#FAFAFA`).
   - Pinned **All-Day / Multi-Day strip** above the hour scroll area (spans across covered days, caps at 3 rows with `+N` toggle).
   - Scrollable 24-hour grid (`00:00..24:00`) with hairline hour rules, subtle half-hour ticks, live **Vermilion (`#D9381E`) "now" line** on today's column, and initial auto-scroll to working hours (`08:30`) or current hour.
   - Pre-packed `TimeGridBlock`s (computed off-UI-thread: `(col, start_min, end_min, lane, lane_count)`):
     - Pure monochrome visual encoding (never rainbow colors):
       - Primary/writable calendar: `#F5F5F5` fill + solid `2.5px` `#111111` left rail.
       - Secondary / read-only calendar: `#FAFAFA` fill + `1.5px` `#8A8A8A` left rail (or dotted rail).
       - `needsAction` invite: `#FFFFFF` fill + dashed `#111111` border + tiny **Signal Blue (`#1A56DB`)** dot.
       - `declined` event: muted `#8A8A8A` strikethrough title.
       - `Free` (transparent) event: crisp `#FFFFFF` fill + `1px` `#BCBCBC` border.
       - Selected/cursor event: solid `#181818` outline + `#EAEAEA` wash.
     - Displays title, compact time, video icon/tag if call URL present, and calendar short label when >1 calendar is visible.
   - Pointer & Touch Interactions (all snapped to **15-minute increments**; redraws ONLY when snapped slot changes):
     - Click/tap event → selects & previews `calendar.event` (`⏎` / double-click / tapping already-previewed event focuses it).
     - Drag on empty slot → live dashed ghost block → release opens `calendar.draft` prefilled with `[start, end]`.
     - Drag writable event body / bottom resize handle → live ghost → release commits quick reschedule (or opens recurring scope prompt for recurring events); `Esc` cancels drag.
2. **`Brick::MonthGrid(MonthGridModel)`** *(Monday-first 6-week calendar grid; reusable for Calendar Month & date pickers)*:
   - 7 weekday columns (`Mon..Sun`) × 6 week rows (42 cells), dark Today badge, softened weekends & outside-month days, selected-day monochrome wash.
   - Up to 3 single-line event chips per cell (pre-computed in background snapshot; zero full-month scans on paint) + `+N more` indicator.
   - Click/tap date → opens/previews `calendar.agenda / day:YYYY-MM-DD`; click/tap event chip → previews `calendar.event`.
3. **`Brick::TimeTracks(TimeTracksModel)`** *(horizontal time axis × vertical participant/resource rows; powers Find a Time)*:
   - Shared hour ruler across the checked window (e.g. `09:00..17:00`).
   - Stacked rows: combined **`You`** row (all owned connected calendars) + one row per guest with source-account caption.
   - Interval rendering: solid monochrome `#D4D4D4` busy blocks, diagonal monochrome stripes for **Unknown / No Access / Error** rows (never rendered as empty free space!), and a crisp `#111111` outlined draggable selection frame spanning every row.
   - Overlap banner above tracks naming any colliding events/participants; suggested open slot pills below tracks (1-click/tap to snap selection).
   - Hover (Desktop) or long-press/tap (Fold 8) on a busy block shows a compact monochrome detail popover (title, exact times, location, source calendar — or `Busy` if private/unreadable).

---

## 4. Panels, Navigation, Shortcuts & Fold 8 Parity

All panels follow [DESIGN.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/calendar/docs/DESIGN.md): zero per-panel titlebars/eyebrows, actions strictly in the Bottom Action Bar, single-event actions live on `calendar.event` with `preview_shortcut` (zero footer duplication!), and **never hijack global `h`/`l`/`←`/`→` panel focus or `j`/`k`/`↓`/`↑` vertical stepping**.

### Launcher Roots
- **`Calendar`** → `calendar.grid` (`default`, width `8u`)
- **`Calendar · Agenda`** → `calendar.agenda` (width `5u`)
- **`Calendar · Month`** → `calendar.month` (width `7u`)
- **`New Event`** → `calendar.draft` (`arg = "new"`, width `5u`)
- **`Accounts`** → `accounts.list` (width `5u`, replaces Mail-only launcher entry)

*(Calendar roots do not displace `mail.inbox` as the initial panel on a fresh store.)*

### 1. `calendar.grid` (`arg = "" | "day:YYYY-MM-DD" | "days:N"`, width `8u`)
- **Responsive Day Count**:
  - Auto mode (default): Desktop `>= 7u` → **7-day Week (Mon–Sun)**; `5..=6u` → **3-day**; `4u` (Sidebar / narrow split) → **1-day**. Fold 8 Cover (`1×4u`) → **1-day**; Fold 8 Inner (`2×4u`) → **3-day** (5-day in Fullscreen).
  - Explicit override via `1`..`7` or `w` (7d) persists per panel until changed.
- **Bricks**: `Header` (date range title, e.g. `Dec 7 – 13, 2026`, + inline stats: filter/event count & sync freshness) + compact inline filter bar (`/` activates identical `@tag` + FTS5 filter grammar) + `Brick::TimeGrid`.
- **Filter Grammar** (shared identically across Grid, Agenda, Month):
  - Free text (FTS5 over title, description, location, organizer, guests)
  - `@calendar:<name>`, `@source:<id>`, `@account:<email>`, `@with:<person>`, `@date:YYYY-MM-DD`, `@after:<ts>`, `@before:<ts>`, `@video` / `@meet`, `@invited`, `@all_day`
- **Navigation & Actions**:
  - `j`/`k` (`↓`/`↑`): step chronologically across visible events (updating live `calendar.event` Preview).
  - `⏎`: focus previewed event.
  - `c`: New Event (`calendar.draft / new:<focused_date>`)
  - `/`: Focus filter
  - `t`: Today
  - `[` / `]`: Previous / Next period (or horizontal swipe on Fold 8)
  - `g`: Switch View (`Grid` → `Agenda` → `Month`, keeping filter & focus date) — plus `1`–`7` (day count), `w` (Week), `a` (Agenda), `⇧M` (Month)
  - `s`: Calendars / Sources (`calendar.sources`)
  - `⇧R`: Sync Now
  - `⇧A`: Accounts (`accounts.list`)
- **Zero-Account Empty State**: Concise message + **`Open Accounts`** action (`accounts.list`).

### 2. `calendar.agenda` (`arg = "" | "day:YYYY-MM-DD"`, width `5u`)
- **Bricks**: `Header` (`Agenda` or formatted date + sync status) + `ListView` (with date `section_header` dividers).
- **Row Layout**:
  - Title + Signal Blue dot if `needsAction` + subtle video/recurring markers.
  - Subtitle: time range (`09:30 – 10:30` or `All day`, multi-day span shown clearly) + location/call provider.
  - Meta: calendar name (+ account email when >1 Google account is connected).
- **Range & Auto-Prefetch**: Default view starts at "now" (including events still in progress). Scrolling near the end requests `+365d` automatically in the background (coalesced; idle redraws never extend the range).
- **Actions**: Same parent navigation bar as `calendar.grid` (`⏎` Open, `/` Filter, `c` New Event, `t` Today, `g` Switch View, `s` Calendars, `⇧R` Sync, `⇧A` Accounts).

### 3. `calendar.month` (`arg = "" | "YYYY-MM"`, width `7u`)
- **Bricks**: `Header` (`December 2026` + sync freshness) + compact inline filter bar + `Brick::MonthGrid`.
- **Navigation & Actions**:
  - `j`/`k` (`↓`/`↑`): step week/day cursor; `⏎` opens/previews Day Agenda (`calendar.agenda / day:YYYY-MM-DD`); clicking an event chip previews `calendar.event`.
  - `[` / `]`: Previous / Next Month; `t` Today; `c` New Event (on selected date); `/` Filter; `g` Switch View; `s` Calendars; `⇧R` Sync; `⇧A` Accounts.

### 4. `calendar.event` (`arg = "<event_id>"`, width `5u`)
- **Bricks**:
  - `Header` (title + status pill if `Needs reply` / `Declined` / `Tentative` / `Pending` / `Read-only` / `Conflict`)
  - `Meta` (When in local + original TZ, Recurrence summary, Calendar & Account → `calendar.sources`, Location, Video Call link + provider, Organizer, Guests with RSVP badges & `(optional)`, Reminders, Show-As & Visibility)
  - `RichDocument` (sanitized HTML / plain description with clickable links & selectable prose)
- **Actions** *(all non-conflicting single-key shortcuts work directly from Preview via `preview_shortcut`!)*:
  - `v` — **Join Call** *(shown ONLY when a video URL is present; opens via `Effect::OpenUrl`)*
  - `y` — **Yes** / `m` — **Maybe** / `n` — **No** *(shown ONLY when the connected account is an attendee on a writable calendar; active choice emphasized)*
  - `e` — **Edit** *(shown ONLY when effective rights allow editing: writable calendar + organizer or `guestsCanModify`)*
  - `d` — **Duplicate** *(opens fresh `calendar.draft` on a writable calendar; requests fresh Meet if original had Meet)*
  - `o` — **Open in Google** *(opens event `htmlLink` in OS browser — always available, essential for special Google event types)*
  - `⌫` — **Delete** (`Tone::Alert` — inline confirmation + recurring scope selector if recurring; organizer cancels vs attendee removes own copy)

### 5. `calendar.draft` (`arg = "new" | "new:<iso_start>" | "new:<iso_start>:<iso_end>:<source_id>" | "edit:<event_id>" | "dup:<event_id>" | "draft:<draft_id>"`, width `5u`)
- **Bricks**:
  - `Header` (`New Event` / `Edit Event` + lifecycle badge: `Draft`, `Saving…`, `Saved`, `Conflict`, `Failed`)
  - Optional `Text` (`Callout(Tone::Alert)`) banner on validation error, ETag conflict, or failed write
  - `Form`:
    - `Title` (`TextLine`)
    - `Calendar` (`Select` across writable calendars; read-only when editing an existing event)
    - `All-day` (`Toggle`)
    - `Start` & `End` (`TextLine` accepting `YYYY-MM-DDTHH:MM`, RFC3339, or `YYYY-MM-DD` exclusive end when all-day; strict IANA DST checks)
    - `Time zone` (`TextLine` searchable by IANA zone or city)
    - `Guests` (`TextLine`, comma-separated, `?email` optional; local autocomplete from cached guests/organizers, non-spam Mail correspondents, connected accounts)
    - `Location` (`TextLine` with recent-locations autocomplete)
    - `Google Meet` (`Toggle`, shown/enabled when calendar supports `hangoutsMeet`; displays pending/ready Meet link when present)
    - `Repeat` (`Select` presets: `None`, `Daily`, `Weekly`, `Monthly`, `Yearly`, `Custom` + conditional RFC 5545 `RRULE` `TextLine`)
    - `Apply to` (`Select`: `This event`, `This & following`, `All events` — shown ONLY when editing an existing recurring event)
    - `Show as` (`Select`: `Busy`, `Free`)
    - `Visibility` (`Select`: `Default`, `Public`, `Private`, `Confidential`)
    - `Reminders` (`TextLine`: `default`, empty = none, or `popup:10,email:60` with presets)
    - `Notify guests` (`Toggle`, shown when guests exist or on existing shared event)
    - `Guest permissions` (`Toggle`s: `Guests can modify`, `Guests can invite`, `Guests can see list`)
  - `Editor` (`Description / Notes`, backed by `LocalUndoStack` `⌘Z`/`⇧⌘Z`).
- **Draft Persistence & Actions**:
  - Debounced `500ms` local persistence to `calendar_drafts` in `superapp.db` off the UI thread (and flushed before submit/shutdown); saving to Google waits for the latest local revision.
  - `⌘⏎` — **`Save`** (or **`Save & Notify`** when `notify = true` and guests exist)
  - `f` — **`Find a Time`** (opens `calendar.availability / draft:<draft_id>` as joined child right beside draft)
  - `⌘⌫` — **`Discard`** (`Tone::Alert` — removes local draft without touching remote event)
  - On conflict/failure: **`Review Latest`** (opens live `calendar.event`), **`Retry`** (for retryable network/ambiguous failures only — never blind-retrying a 412 conflict!), **`Dismiss Error`**.

### 6. `calendar.availability` (`arg = "draft:<draft_id>"`, width `6u`)
- **Bricks**:
  - `Header` (`Find a Time` + coverage badge: `All checked`, `Partial coverage`, `Stale — recheck`, `Checking…`)
  - `Form` (compact controls: `Date` with `←`/`→`, `Duration` presets `15/30/45/60/90m` up to `8h`, `Hours` default `09:00–17:00`, `Time zone`)
  - `Brick::TimeTracks` (combined `You` row + guest rows, busy blocks with hover/tap event details, striped unknown/denied/error rows, outlined 15-min snapped draggable selection, overlap summary, suggested open slots)
- **Rules**:
  - Missing/denied/errored calendars stay striped **Unknown** — never treated as free. `"Works for everyone"` is ONLY shown when 100% of participants have fresh, successful coverage over the whole window.
  - Changing duration resizes selection & recalculates suggestions locally from checked intervals without invalidating freshness.
  - Editing date/hours/TZ/guests/account, or results older than **5 minutes**, marks coverage **Stale** and disables **`Use This Time`** until re-checked.
- **Actions**: `r` **`Check Availability`**, `[` / `]` Prev/Next Day, `⌘⏎` **`Use This Time`** (applies snapped `[start, end]` to parent local draft and focuses draft — never auto-submitting to Google!).

### 7. `calendar.sources` (`arg = ""`, width `5u`)
- **Bricks**: `Header` (`Calendars` + visible/total stat) + `ListView` of all calendars across connected Google accounts (title, account, role, TZ, Meet capability, visibility state, sync freshness/error).
- **Actions**: `Space` / `⏎` Toggle Visibility, `e` **`Show Events`** (opens filtered Grid/Agenda for `@source:<id>`), `c` **`New Event Here`**, `⇧R` **`Sync Now`**, `⇧A` **`Accounts`**.

### 8. Shared `Accounts` (`accounts.list`, `accounts.detail`, `accounts.setup`)
- **`accounts.list`** (`width 5u`, alias `mail.accounts`): Lists all Google & Fastmail connections with email, provider, enabled services (`Mail`, `Calendar`), granted-scope health, and sync errors. Actions: `Add Google`, `Add Fastmail`, `Sync All`, `Open`.
- **`accounts.detail`** (`arg = "<account_id>"`, width `5u`): `Header` + `Meta` (identity, `google_sub` verified badge, granted scopes, per-service errors) + `Form` (`Mail` toggle, `Calendar` toggle) + Actions: `Reconnect / Grant Scopes`, `Disconnect Account` (`Tone::Alert`, second confirmation, warns of ALL affected apps, blocks if outgoing writes are pending unless explicitly discarded).
- **`accounts.setup`** (`arg = "google" | "fastmail" | "gmail"`, width `5u`, alias `mail.account_setup`): Provider setup with Google service checkboxes (`Mail`, `Calendar`) and Fastmail JMAP token setup.

---

## 5. Shared Google Accounts, OAuth & Calendar Provider Protocol

### A. Shared Google OAuth 2.0 PKCE (`crates/accounts`)
- Reuses v2's proven macOS loopback (`http://127.0.0.1:<port>/callback`) and Android Galaxy Fold 8 loopback + `OAuthKeepAliveService` + Chrome Custom Tabs auto-return flow, storing refresh/access tokens strictly in `secrets.vault` (macOS) / `AndroidCredentialBridge` (Fold 8) — **never** in SQLite, `EffectLog`, logs, or Agent outputs.
- **Scopes**:
  - Identity: `openid email profile`
  - Mail (when `mail_enabled`): `https://www.googleapis.com/auth/gmail.modify https://www.googleapis.com/auth/gmail.settings.basic`
  - Calendar (when `calendar_enabled`):
    - `https://www.googleapis.com/auth/calendar.calendarlist.readonly`
    - `https://www.googleapis.com/auth/calendar.events`
    - `https://www.googleapis.com/auth/calendar.events.freebusy`
- **Union-Scope & Safety Invariants**:
  - Google's installed-app OAuth does not support incremental authorization: enabling Calendar on an existing Gmail account requests the **union** of enabled services' scopes.
  - Verifies returned `sub` (from ID token / `userinfo`) matches the target account on reconnect; mismatched identity is rejected cleanly.
  - Verifies returned `scope` covers currently enabled services before committing the new grant; if Google omits `refresh_token` on re-consent, preserves the existing valid refresh token only if scopes are compatible, otherwise surfaces a clear re-consent error without breaking Mail.
  - Per-account async mutex serializes token refresh across `MailEngine` and `CalendarEngine`.
  - Disabling Calendar sets `calendar_enabled = 0`, stops calendar sync, and preserves Mail's grant and cached data.

### B. `CalendarProvider` Trait & Google Calendar REST API v3 (`crates/calendar`)
- Trait boundary (`list_calendars`, `list_events_window`, `get_event`, `create_event`, `patch_event`, `delete_event`, `free_busy`) keeps Google-specific wire details isolated so CalDAV can be added cleanly later.
- **Endpoint & Transport Guards**:
  - Production base strictly locked to `https://www.googleapis.com/calendar/v3` (`test-harness` feature permits explicit loopback mock URLs only); `redirect::Policy::none()`; 30s timeout.
  - Rate-limit handling: retries HTTP `429` and `403` (`rateLimitExceeded` / `userRateLimitExceeded`) honoring `Retry-After` + jittered backoff without putting accounts in sticky error state.
- **Sync Window & Atomic Snapshot Replacement**:
  - Rolling window starts at `[now - 90d, now + 365d]` and automatically expands when the user or Agent inspects dates outside cached coverage.
  - Fetches paginated `events.list?singleEvents=true&timeMin=...&timeMax=...` per active source and replaces cached occurrences for that window atomically inside one SQLite transaction ONLY after all pages succeed.
  - Foreground refresh every 5 minutes, on app resume, on `⇧R`, and post-write.
- **Write Reliability, Idempotency & Recurrence**:
  - **Create**: persists a deterministic valid Google base32hex `remote_event_id` + `op_id` before HTTP `POST`; timeout retries check/recover `409 Already Exists` without duplicating events.
  - **Update**: sends `PATCH` with `If-Match: <etag>` so unexposed Google fields survive. On `412 Precondition Failed`, fetches and caches the latest server event immediately, moves draft to `conflict` state (blocking blind retry), and surfaces **`Review Latest`**.
  - **Recurring `this & following` Split**: persists both steps (`master_truncate` + `new_series_id`) in `calendar_pending_ops` so retry after partial failure finishes the split without creating a second replacement series. Rejects complex multi-`RRULE`/`RDATE` series with **`Open in Google`**.
  - **Meet**: sends `conferenceData.createRequest` (`requestId = op_id`, `hangoutsMeet`) with `conferenceDataVersion=1`; only displays `Join Call` once a real video entry point URL is returned.
  - **Universal Video-Link Extraction**: parses `conferenceData.entryPoints` (`video`), `hangoutLink`, `location`, and `description` (`https://` only) for Google Meet, Zoom, Microsoft Teams, Jitsi, Webex, and Whereby, caching `(video_url, video_provider)` on `calendar_events`.
- **FreeBusy (`POST /freeBusy`)**:
  - Batched up to Google's 50-calendar / 14-day limits.
  - Queries all connected owned calendars + requested guests; for any guest returning `notFound` / `groupTooBig` / access error on the draft's account, automatically falls back across remaining connected Google accounts (recording which account succeeded or which accounts were tried + exact reasons).
  - After busy intervals arrive, lazily fetches readable event titles/times/locations for busy blocks in the background (again with multi-account fallback) without delaying time selection; private/unreadable events stay `Busy`.

---

## 6. Unified `superapp.db` Schema & Declarative Docs

All tables live in `superapp.db` under `app_migrations` (`accounts` and `calendar`), documented declaratively via `TableSchemaDoc` (verified automatically by `verify_schema_parity` against `PRAGMA table_info`, visible in SQL Explorer, and queryable read-only by Agents & Custom Panels).

### A. `accounts` Table Migration (Lossless Extension of Existing Mail Table)
Adds columns to existing `accounts` table via `ALTER TABLE` (`app_migrations('accounts')` v1):
- `google_sub TEXT NOT NULL DEFAULT ''` (verified immutable Google subject)
- `granted_scopes TEXT NOT NULL DEFAULT ''` (space-separated granted OAuth scopes)
- `mail_enabled INTEGER NOT NULL DEFAULT 1` (existing Mail accounts stay enabled!)
- `calendar_enabled INTEGER NOT NULL DEFAULT 0` (deliberate opt-in via Accounts)
- `calendar_last_error TEXT`

*(All existing Mail account IDs, aliases, threads, messages, drafts, and vault keys remain 100% untouched.)*

### B. Calendar Tables (`SyncTablePolicy::LocalOnly`)

| Table | Purpose & Key Columns |
|---|---|
| `calendar_sources` | `id` (UUIDv7 TEXT PK), `account_id` (FK `accounts.id` ON DELETE CASCADE), `remote_id`, `title`, `time_zone`, `access_role`, `is_primary`, `supports_meet`, `visible` (local display filter), `active`, `last_synced_at`, `last_error`, `UNIQUE(account_id, remote_id)` |
| `calendar_events` | `id` (UUIDv7 TEXT PK), `source_id` (FK `calendar_sources.id` ON DELETE CASCADE), `remote_id`, `ical_uid`, `recurring_event_id`, `title`, `start_ms`, `end_ms`, `start_date` (`YYYY-MM-DD`), `end_date` (exclusive), `all_day`, `event_tz`, `location`, `description_plain`, `description_html`, `description_doc_json`, `doc_version`, `organizer_email`, `organizer_name`, `attendees_json`, `guests_search`, `self_response`, `status`, `event_type`, `visibility`, `transparency`, `video_url`, `video_provider`, `html_link`, `etag`, `raw_json`, `active`, `UNIQUE(source_id, remote_id)` — indexed on `(start_ms, end_ms)` and `(source_id, start_ms)` |
| `calendar_events_fts` | SQLite **FTS5** virtual table indexing `title`, `location`, `description_plain`, `organizer_name`, `organizer_email`, `guests_search` (maintained by triggers; hidden shadow tables) |
| `calendar_drafts` | `id` (UUIDv7 TEXT PK), `source_id`, `event_id` (nullable for new), `revision` (INTEGER), `form_json`, `base_etag`, `base_raw_json`, `state` (`draft`\|`saving`\|`saved`\|`conflict`\|`failed`), `last_error`, `updated_at` |
| `calendar_pending_ops` | `id` (UUIDv7 TEXT PK), `account_id`, `source_id`, `draft_id`, `event_id`, `op_kind` (`create`\|`update`\|`split_following`\|`delete`\|`rsvp`), `client_event_id`, `split_event_id`, `payload_json`, `base_etag`, `effect_id`, `state` (`pending`\|`running`\|`done`\|`failed`\|`conflict`), `uncertain` (INTEGER), `attempts`, `next_retry_at`, `result_json`, `last_error`, `updated_at` |
| `calendar_sync_state` | `id` (CHECK `id = 1`), `window_start_ms`, `window_end_ms`, `requested_gen`, `completed_gen`, `last_synced_at`, `last_error` (`hidden_from_agent: false` so Agents inspect sync coverage directly) |
| `calendar_availability` | `id` (UUIDv7 TEXT PK), `draft_id`, `account_id`, `request_json`, `coverage_json`, `slots_json`, `details_json`, `state` (`pending`\|`ready`\|`failed`), `checked_at`, `last_error` |

---

## 7. Agents Surface (`AppRegistry` Integration)

Following [AGENTS_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/calendar/docs/AGENTS_SPEC.md), **Agents read Calendar & Accounts directly via `sql_query` + `sql_schema`** (zero bespoke read tools). Calendar registers only typed network/mutation actions (`defer_loading: true`, strict JSON Schemas with `additionalProperties: false`):

| Action | Lane | Gate | Purpose |
|---|---|---|---|
| `calendar.sync` | `BackgroundWorker` | `AutoRun` | Trigger immediate calendar/event refresh for an account or all accounts |
| `calendar.ensure_range` | `BackgroundWorker` | `AutoRun` | Expand cached range to cover `[start, end]`, returning coverage + `loading` status |
| `calendar.create_draft` | `CoreShell` | `AutoRun` | Prepare a persistent local draft (new / edit / duplicate) & open `calendar.draft` |
| `calendar.update_draft` | `CoreShell` | `AutoRun` | Revise an existing local draft by `(draft_id, revision)` |
| `calendar.discard_draft` | `CoreShell` | `AutoRun` | Discard a local unsent draft |
| `calendar.check_availability` | `BackgroundWorker` | `AutoRun` | Run multi-account Google FreeBusy (external read, ≤14d, ≤50 cals) and open `calendar.availability` |
| `calendar.apply_availability_slot` | `CoreShell` | `AutoRun` | Apply a snapped start/duration from a fresh availability result to its local draft |
| `calendar.create_event` | `BackgroundWorker` | `AskApproval` | Create & queue an event on an explicit writable `source_id` (requires explicit `notify`) |
| `calendar.commit_draft` | `BackgroundWorker` | `AskApproval` | Queue exact reviewed `(draft_id, revision)` for Google Calendar write |
| `calendar.update_event` | `BackgroundWorker` | `AskApproval` | Patch explicit `(event_id, etag)` with `changes`, explicit `scope`, and `notify` |
| `calendar.delete_event` | `BackgroundWorker` | `AskApproval` | Delete explicit `(event_id, etag)` with explicit `scope` and `notify` |
| `calendar.respond` | `BackgroundWorker` | `AskApproval` | Send RSVP (`accepted`\|`tentative`\|`declined`) for explicit `event_id` |
| `calendar.retry_op` | `BackgroundWorker` | `AskApproval` | Retry a failed/uncertain `calendar_pending_ops` entry using its original idempotent identity |

- **Panel Context (`⌘I` / `⇧⌘A`)**:
  - `calendar.grid` / `calendar.agenda` / `calendar.month`: active view, visible `[start, end]`, display TZ, active filter, visible source IDs, visible event IDs, sync freshness & errors.
  - `calendar.event`: exact `(source_id, account_id, event_id, etag)`, organizer, effective edit rights, recurring master/instance info, video URL, local draft/pending ops.
  - `calendar.availability`: queried window, participants, per-guest coverage/unknown status, freshness timestamp.
  - `accounts.*`: public account IDs, emails, enabled services, granted scope names, errors — **never** secrets or tokens.

---

## 8. Testing & Verification Plan

Matching [TESTING.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/calendar/docs/TESTING.md):
1. **Layer 1 (`crates/core` headless)**: Grid day-count adaptation & overlap lane packing, Agenda section headers & `@tag` filter grammar, Month 42-day projection, keyboard shortcut non-collision (`Preview` `v`/`y`/`m`/`n`/`e`/`d`/`o`/`⌫`), Find-a-Time staleness & coverage invariants, `AppRegistry` schema parity.
2. **Layer 2 (`crates/accounts` + `crates/calendar` + `crates/calendar-test-support`)**:
   - Mock Google Calendar v3 HTTP server covering paginated list sync, atomic window replacement on mid-page failure, ETag `412` conflict + cache refresh + recovery, idempotent create retry on timeout/`409`, recurring `this` / `all` / two-step `following` split & partial-split retry, async Meet creation, universal video-link extraction (Meet/Zoom/Teams/Jitsi/Webex/Whereby), IANA DST ambiguous/skipped times & exclusive all-day bounds, multi-account FreeBusy fallback + partial failure (*unknown ≠ free*) + lazy hover details, 429/403 rate-limit backoff, and union-scope OAuth safety (partial grant never wipes Mail; `sub` mismatch rejected).
3. **Layer 3 (`crates/desktop/tests/suite.rs`)**: Headless GPUI end-to-end journeys (Grid → Preview → RSVP/Join, drag-to-create & drag-to-move/resize with 10,000-move perf regression asserting redraws happen ONLY on 15-min snap transitions, Month → Day Agenda → Event, Draft → Find a Time → Use This Time → Save, Accounts enable/disable Calendar without breaking Mail, Agent `sql_query` + `calendar.create_draft` + `AskApproval` commit).
4. **Layer 4 (Native macOS Metal + Android Fold 8)**: `--bench-overview` `≥ 60 FPS` with populated Time-Grid + Event Preview, zero clippy/Kotlin warnings, Android JNI snapshot parity tests, and live Fold 8 Cover/Inner + macOS verification in `scripts/verify.sh`.

---

## 9. Implementation Milestones

Each milestone compiles cleanly with zero warnings (`cargo clippy --workspace --all-targets -- -D warnings`, Kotlin `allWarningsAsErrors`), passes all tests, and maintains macOS + Fold 8 parity:

1. **M1 — Shared `crates/accounts` & Unified Accounts App**:
   - Extract Google OAuth 2.0 PKCE + union-scope consent + serialized token refresh into `crates/accounts`; lossless `accounts` table migration (`google_sub`, `granted_scopes`, `mail_enabled`, `calendar_enabled`).
   - Wire `accounts.list`, `accounts.detail`, `accounts.setup` (with backward-compatible `mail.accounts` / `mail.account_setup` aliases) across core, desktop, and Android; verify existing Mail suite stays 100% green.
2. **M2 — `crates/calendar` Engine, Schema & Mock Suite**:
   - Implement `superapp.db` Calendar tables + FTS5 + `TableSchemaDoc` parity, `CalendarProvider` trait, Google Calendar v3 client, rolling range sync, `chrono-tz` TZ/DST + RRULE engine, universal video-link extractor, durable drafts & `calendar_pending_ops` (idempotent creates, ETag conflicts, recurring splits, Meet, RSVP), and multi-account FreeBusy engine with full `crates/calendar-test-support` mock coverage.
3. **M3 — Spatial Bricks & Core Views (Time-Grid, Agenda, Month, Event, Sources)**:
   - Add `ListRow::section_header`, `FormField::Toggle`, `Brick::TimeGrid`, and `Brick::MonthGrid` across `core`, GPUI (`crates/desktop`), and Compose (`android/`).
   - Wire `calendar.grid` (default), `calendar.agenda`, `calendar.month`, `calendar.event` (with universal `v` Join Call & RSVP), and `calendar.sources` with live hydration, auto-range expansion, and full desktop + Fold 8 Cover/Inner UX.
4. **M4 — Draft Editor, Grid Direct Manipulation & Find a Time**:
   - Implement `calendar.draft` (full fields, local autocomplete, debounced persistence, `LocalUndoStack`, conflict recovery) and Time-Grid 15-min drag-to-create / move / resize.
   - Add `Brick::TimeTracks` across GPUI & Compose and wire `calendar.availability` (multi-account FreeBusy tracks, hover/tap busy details, draggable selection, live duration resize, staleness guards).
5. **M5 — Agents Actions, Panel Context & Full Verification**:
   - Register all `calendar.*` `AppActionSpec`s (`AutoRun` vs `AskApproval`) and rich Panel Context hooks (`⌘I` / `⇧⌘A`).
   - Add desktop E2E journeys, 10k-move drag perf test, Android JNI golden snapshots, `--bench-overview` 60/120 FPS check, and integrate into `scripts/verify.sh --full`.
