# Superapp v2 — RSS Reader Specification

> **Status**: Draft awaiting approval before M1 implementation.
> **Companion docs**: [DESIGN.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/rss/docs/DESIGN.md) (monochrome light, Preview, Sidebar, Overview, 60/120 FPS, Fold 8 parity), [MAIL_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/rss/docs/MAIL_SPEC.md), [AGENTS_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/rss/docs/AGENTS_SPEC.md), [SYNC_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/rss/docs/SYNC_SPEC.md), [CUSTOM_PANELS_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/rss/docs/CUSTOM_PANELS_SPEC.md), [TESTING.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/rss/docs/TESTING.md).
> **v1 reference**: `main:docs/book/src/rss.md`, `main:app/src/apps/rss/*`, `main:app/src/reader/*`, `main:e2e/rss/*` (CR-017 inline media, single sequential worker, `rss_seen` replication, OPML import).

---

## 1. Product Scope & Confirmed Decisions

RSS brings a fast, calm, oldest-first reading queue and feed subscription manager into Superapp v2 — preserving v1's radical minimalism (*oldest-first queue, editable `@unseen` default, single sequential refresher, OPML import, inline `<video>`/`<audio>` playback, synced subscriptions & read marks with device-local article caches*) while upgrading cleanly to v2's unified `superapp.db`, Cloudflare DO E2EE sync, shared Omamail-based native `RichDocument` engine, SQLite FTS5 body search, site URL auto-discovery, Agents, and macOS GPUI + Android Galaxy Fold 8 parity.

### Confirmed Decisions (In Scope for v1 of RSS)
1. **Oldest-First Reading Queue & Minimal Subscriptions**:
   - Two Launcher roots: **`RSS`** (`rss.articles`, reading queue) and **`Feeds`** (`rss.feeds`, subscriptions).
   - Reading queue sorts **oldest-first** (`published_ms ASC, id ASC`) with `@unseen` pre-filled in the `ListView` filter by default. Clear the filter to browse the complete local archive.
   - The active article filter persists across restarts locally (and restoring an open article panel never auto-marks it seen).
   - Subscriptions stay strictly flat (no folders/categories; OPML folder hierarchies are flattened on import).
2. **Auto-Mark Seen + Explicit Recovery (No Global `⌘Z`)**:
   - Opening/focusing an article (or clicking/tapping to preview it) marks it seen immediately; keyboard-walking rows in `ListView` marks seen after a brief smart preview dwell (`650ms`, matching Mail's `AUTO_READ_DWELL_MS`, preventing rapid `↓ ↓ ↓` navigation from wiping unread items).
   - `ListView` post-mutation retention keeps a newly-seen cursor row visible under `@unseen` until the cursor moves.
   - Because v2 intentionally replaces global workspace `⌘Z` with local undo + Dedicated Navigational History (`⌘[` / `⌘]`):
     - Explicit **`Toggle Unread`** (`U` / `⇧U` in Preview) on single cursor/article OR batch marks, plus **`Mark Read`** (`R`) on unread cursor/batch.
     - **10-Second Actionable Global Alerts** in the Bottom Action Bar (`[Undo]`):
       - Unsubscribing 1 or `N` feeds (`D` / `#`): soft-unsubscribes (`subscribed = 0`, preserving local cache & read marks), advances cursor directionally, and offers `"Unsubscribed from N feed(s) [Undo]"`.
       - Batch OPML Import: offers `"Imported N feeds [Undo]"` reverting strictly the feeds newly subscribed by that batch.
3. **Site URL Auto-Discovery + RSS 2.0 / RSS 1.0 (RDF) / Atom 1.0 / JSON Feed**:
   - Pasting a direct feed URL subscribes immediately; pasting a website/blog URL (e.g., `https://grumpy.website`) fetches the page (SSRF-guarded) and discovers `<link rel="alternate">` RSS/Atom/JSON Feed URLs (auto-subscribing when 1 feed is found, or presenting a clean inline picker when multiple feeds are advertised).
   - Pure-Rust bounded feed parser built directly on already-cached workspace dependencies (`quick-xml`, `serde_json`, `chrono`, `encoding_rs`) — 100% offline-compilable on macOS and Android with zero heavy XML/feed crate bloat.
4. **Single Sequential Refresh Worker & Durable Local Cache**:
   - Strictly **one** background worker and shared HTTP pool for all subscriptions (eliminating v1's 256-FD exhaustion after OPML import), refreshing every **15 minutes** sequentially.
   - Conditional HTTP (`ETag` / `Last-Modified` → `304 Not Modified`), 30s timeout, ≤ 5 redirects with **SSRF DNS re-validation on every hop**, 8 MiB feed body cap, and `rss.fetch` entries in `EffectLog`.
   - Articles persist `raw_content`, `content_type`, and `base_url` locally so `rich_html::DOC_VERSION` upgrades rebuild every cached reading automatically without re-fetching — including articles rolled off a publisher's rolling feed or belonging to unsubscribed feeds.
   - Entries remain cached when dropped from a publisher's feed window; in-flight responses for an unsubscribed feed are discarded without reviving it.
5. **SQLite FTS5 Full-Text Search**:
   - Instant full-text search across article **title, author, feed title, and plain-text article body** inside `rss.articles`, combined seamlessly with `@unseen`, `@seen`, `@feed:`, `@feed_id:`, `@author:`, and `@date` (`=`, `:`, `>`, `>=`, `<`, `<=`) filters.
6. **Lean OPML Import**:
   - `rss.import` accepts either a **local file path** (e.g. `~/Downloads/feeds.opml`) OR **pasted OPML XML text** directly (so both macOS and Fold 8 work cleanly without platform file-picker chrome).
   - UTF-8 ≤ 2 MiB, rejects `<!DOCTYPE ...>`, tolerates legacy unescaped `\"` / bare `&` / `<` inside attributes, skips `isComment="true"` subtrees, flattens nested folders, deduplicates URLs, preserves existing read state and restores cached removed feeds, and commits atomically.
7. **Shared Native HTML Engine + GPU-Safe Inline `<video>` & `<audio>` Streaming (v1 CR-017 Parity)**:
   - Extracts `crates/mail`'s Omamail-based HTML → `RichDoc` engine + SSRF-safe public-HTTP image proxy into a shared workspace crate **`crates/rich-html`** (extended with `base_url` relative URL resolution and `<video>`/`<audio>` extraction).
   - Default article presentation is **Reader View** (clean Swiss monochrome typography) with optional **`V` / `⇧V`** toggle to **Original View** and **`O` / `⇧O`** (`Show Original`) to open the publisher permalink in the OS browser.
   - Native inline **`DocBlock::Media`** playback for HTML-embedded `<video>` (box + poster + play/pause + scrubbable hairline + `autoplay muted` silent loops while on-screen) and `<audio>` (strip alone), rendered via **GPU textures/layers** (macOS `AVPlayer` → `Arc<gpui::RenderImage>`; Android `MediaPlayer` + `AndroidEmbeddedExternalSurface`) so **120 FPS Overview zoom (`⌘O` / pinch)** never breaks. Never fetches streams before Play (except visible `autoplay muted` loops); unplayable formats degrade cleanly to a link.
8. **E2EE Multi-Device Sync (Subscriptions & Read Marks Only)**:
   - Replicates ONLY user decisions — `rss_feeds` (subscriptions) and `rss_seen` (read marks keyed deterministically by `(feed_url, guid)` so marks can arrive before an article is fetched locally) — via v2's existing Cloudflare DO E2EE `SyncTablePolicy::LwwColumns` with **zero relay or wire-protocol changes**.
   - Cached article bodies, rendered docs, images, and fetch bookkeeping stay strictly device-local; a subscription arriving from a peer device automatically wakes the local `RefreshWorker` to fetch without a local gesture.
9. **Unified `superapp.db`, Agents, Custom Panels & Full Cross-Platform Parity**:
   - Declarative `RSS_APP` in `AppRegistry`, read-only `sql.query` / SQL Explorer access, Panel Context (`⌘I` / `⇧⌘A`), `superapp://panel/rss.*` deep links, typed agent actions, and full **macOS GPUI + Android Galaxy Fold 8** (`1×4u` Cover & `2×4u` Inner) parity.

### Explicitly Out of Scope (v1 of RSS)
- RSS/Atom `<enclosure>` and JSON Feed attachment players / podcast queues (media must be embedded as `<video>`/`<audio>` in article HTML, matching v1).
- Native OS file picker for OPML import and OPML export.
- Saved / Bookmarked / Starred articles (`@saved`).
- On-demand Readability / web-page full-article scraping for summary-only feeds (feeds show publisher `content` > `summary`, with `O` to open the original web page).
- Feed folders, nested categories, or tag hierarchies (OPML folders flatten cleanly).
- OS push/local notifications, unread Dock badges, or background refresh while the app is closed.
- Video/audio volume sliders, playback speed controls, subtitles, or picture-in-picture.
- Dark mode (Superapp v2 is strictly monochrome light).

---

## 2. Workspace & Crate Architecture

`superapp-core` remains **100% pure, deterministic, zero-I/O Rust**. Shared HTML narrowing and SSRF-safe remote image proxying are lifted out of `crates/mail` into `crates/rich-html`, and all RSS parsing, discovery, OPML import, SQLite persistence, and sequential HTTP refresh live in a new shared workspace crate `crates/rss` consumed identically by macOS Desktop and Android JNI:

```text
crates/core               Pure ShellState, RSS_APP AppDescriptor (schema/actions/panels),
                          rss_model.rs, apps/rss.rs, state/rss_ops.rs,
                          DocBlock::Media (+ MediaKind), ListView TagKind::Date,
                          GlobalAlertAction::{UndoRssUnsubscribe, UndoRssOpmlImport},
                          superapp://panel/rss.* links, headless E2E suite

crates/rich-html          Extracted shared pure-Rust Omamail HTML -> RichDoc engine +
                          SSRF-safe public-HTTP image proxy/LRU cache (formerly inside
                          crates/mail/src/{html,images.rs}):
                          - adds base_url relative URL resolution (links, images, media)
                          - adds <video>/<audio>/<source> -> DocBlock::Media extraction
                          - consumed identically by crates/mail and crates/rss

crates/storage            Adds "rss_feeds" and "rss_seen" to REPLICATED_TABLE_ORDER,
                          post_apply_lww_projection (rss_seen -> rss_articles.seen +
                          rss_feeds subscribe -> rss_feed_state wake), adds
                          rss_articles_fts* & rss_local_prefs to UNCONDITIONALLY_DENIED_TABLES,
                          schema & sync parity checks

crates/rss                Shared Rust RSS Engine (identical on macOS Desktop & Android JNI):
                          - parse.rs: bounded pure-Rust RSS 2.0 / RSS 1.0 / Atom 1.0 /
                            JSON Feed 1.0-1.1 parser, URL canonicalization, stable GUIDs
                          - discover.rs: SSRF-safe site HTML <link rel="alternate"> discovery
                          - opml.rs: OPML 1.0/2.0 path-or-XML importer + legacy attr repair
                          - db.rs: RssDb migrations (app_migrations('rss') = 1), SyncTx CRUD
                            (chunked <= 200 feeds/batch for large OPML), FTS5 search & date
                            filter query builder, DOC_VERSION lazy rebuild, after_local_writes()
                          - engine.rs: single sequential RefreshWorker (15m cadence, conditional
                            HTTP, 30s timeout, <=5 SSRF-checked redirects, 8 MiB cap), shared
                            remote image prefetch queue, 10s Undo alert timers, RssEvent wakeup

crates/rss-test-support   Dev-only deterministic mock HTTP feed, site-discovery, and media
                          server (offline integration & E2E tests; zero real web traffic)

crates/desktop            Mounts RssEngine (shell/rss_host.rs), wires SyncEvent::RemoteApplied,
                          renders DocBlock::Media in render_rich.rs via macOS AVPlayer +
                          AVPlayerItemVideoOutput (32BGRA -> Arc<RenderImage>) coordinator

crates/android-jni +      Mounts identical RssEngine, wires SyncEvent::RemoteApplied,
android/                  serializes DocBlock::Media, renders Video/Audio in RichDocumentBrick.kt
                          via SDK MediaPlayer + AndroidEmbeddedExternalSurface (GPU-safe zoom),
                          Fold 8 Cover (1x4u) & Inner (2x4u) parity
```

### Optimistic Mutations & Isolated Effects Flow
1. Every user action in `crates/core` (open/preview mark seen, toggle unread, batch mark read/unread, subscribe, unsubscribe, import OPML, refresh, open original, toggle Reader/Original mode) updates `RssCache` optimistically and emits a typed `Effect::Rss*` into `EffectLog`.
2. Host shells (`desktop` / `android-jni`) drain effects to `RssEngine`'s background Tokio runtime.
3. `RssEngine` commits replicated writes (`rss_feeds`, `rss_seen`) through `SyncTx`, executes network fetches outside any SQLite transaction, persists local article/FTS updates atomically, and pushes `RssEvent` hydration snapshots back to `core` + wakes the UI thread (`smol::channel` + `cx.notify()` on GPUI; revision callback on Android).
4. HTTP fetch failures record their error string on `rss_feed_state.error` (surfaced inline on `rss.feeds` and filterable via `@failed`) and mark the corresponding `rss.fetch` entry in `EffectLog` without spamming Global Alerts on background polling; explicit user-triggered failures (invalid feed URL, discovery failure, OPML parse error) show crisp inline errors inside `rss.add_feed` / `rss.import`.

---

## 3. Data Model, SQLite Schema & E2EE Sync Semantics

### 3.1 Deterministic Canonical Identifiers
To guarantee zero duplicate collisions when two devices subscribe to the same feed or read the same article while offline — and so `superapp://panel/rss.article/<id>` deep links work identically across macOS and Fold 8:
- **Canonical Subscription URL (`canonical_feed_url`)**: `http` or `https` only, host required, embedded userinfo (`user:pass@`) rejected, scheme and host lowercased, `#fragment` stripped, default port (`:80` / `:443`) normalized by `url::Url`.
- **Feed ID (`feed_id`)**: first 32 lowercase hex chars (128 bits) of `SHA-256(canonical_feed_url)`.
- **Article & Read-Mark ID (`article_id` / `seen_id`)**: full 64 lowercase hex chars (256 bits) of `SHA-256(canonical_feed_url || "\0" || guid)`.
  - Because `rss_articles.id == rss_seen.id`, applying a synced read mark or checking for a pre-arrived read mark at article ingest is a single O(1) primary-key lookup!

### 3.2 Tables in Unified `superapp.db` (`app_migrations('rss') = 1`)

All synced tables satisfy `crates/storage/src/explorer.rs::verify_sync_policy_invariants` strictly (single `TEXT PRIMARY KEY`, every non-PK column either nullable or declaring an explicit SQL `DEFAULT`).

#### `rss_feeds` (Replicated via `LwwColumns`, Visible to Agents)
```sql
CREATE TABLE rss_feeds (
    id         TEXT PRIMARY KEY NOT NULL,         -- sha256_hex(canonical_feed_url)[..32]
    url        TEXT NOT NULL DEFAULT '' UNIQUE,   -- Canonical feed URL (fragment stripped)
    title      TEXT NOT NULL DEFAULT '',          -- Initial / OPML / discovered title (synced only on subscribe/import)
    subscribed INTEGER NOT NULL DEFAULT 1,        -- 1 = active subscription, 0 = soft-unsubscribed (cache retained)
    created_ms INTEGER NOT NULL DEFAULT 0,        -- Unix ms first subscribed
    updated_ms INTEGER NOT NULL DEFAULT 0         -- Unix ms last subscription state change
);

CREATE INDEX idx_rss_feeds_subscribed ON rss_feeds(subscribed, title COLLATE NOCASE, id);
```
- **Sync Policy**:
  ```rust
  SyncTablePolicy::LwwColumns {
      pk: "id",
      columns: &["url", "title", "subscribed", "created_ms", "updated_ms"],
      required_for_insert: &["url", "subscribed"],
      soft_delete_col: None,
  }
  ```
- Background refreshes NEVER write to `rss_feeds` — publisher title updates live in `rss_feed_state.fetched_title` so 15-minute polling generates **zero** sync traffic! Display title is `COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url)`.

#### `rss_seen` (Replicated via `LwwColumns`, Visible to Agents)
```sql
CREATE TABLE rss_seen (
    id         TEXT PRIMARY KEY NOT NULL,         -- sha256_hex(canonical_feed_url || '\0' || guid)
    feed_id    TEXT NOT NULL DEFAULT '',          -- Deterministic feed_id (no FK so marks may arrive before feed/article!)
    feed_url   TEXT NOT NULL DEFAULT '',          -- Canonical feed URL
    guid       TEXT NOT NULL DEFAULT '',          -- Entry GUID
    seen       INTEGER NOT NULL DEFAULT 0,        -- 0 = unseen, 1 = seen
    updated_ms INTEGER NOT NULL DEFAULT 0         -- Unix ms last toggled
);

CREATE INDEX idx_rss_seen_feed ON rss_seen(feed_id, seen);
```
- **Sync Policy**:
  ```rust
  SyncTablePolicy::LwwColumns {
      pk: "id",
      columns: &["feed_id", "feed_url", "guid", "seen", "updated_ms"],
      required_for_insert: &["feed_id", "feed_url", "guid", "seen"],
      soft_delete_col: None,
  }
  ```
- Read marks are ALWAYS written to `rss_seen` via `SyncTx` and projected atomically onto `rss_articles.seen` (never mutating `rss_articles.seen` directly without writing `rss_seen`).

#### `rss_feed_state` (`LocalOnly`, Visible Read-Only to Agents & SQL Explorer)
```sql
CREATE TABLE rss_feed_state (
    feed_id       TEXT PRIMARY KEY NOT NULL REFERENCES rss_feeds(id),
    fetched_title TEXT NOT NULL DEFAULT '',       -- Latest non-empty title from publisher feed
    checked_ms    INTEGER,                        -- Last refresh completion time (NULL = never fetched)
    error         TEXT NOT NULL DEFAULT '',       -- Empty = healthy; non-empty = last fetch/parse error
    etag          TEXT NOT NULL DEFAULT '',       -- HTTP ETag validator
    last_modified TEXT NOT NULL DEFAULT '',       -- HTTP Last-Modified validator
    requested_seq INTEGER NOT NULL DEFAULT 0,     -- Incremented by manual Refresh / subscribe / peer wake
    completed_seq INTEGER NOT NULL DEFAULT -1     -- Starts < requested_seq so new feeds fetch immediately
);
```

#### `rss_articles` (`LocalOnly`, Visible Read-Only to Agents & SQL Explorer)
```sql
CREATE TABLE rss_articles (
    id                TEXT PRIMARY KEY NOT NULL,  -- Exact same sha256_hex(canonical_feed_url || '\0' || guid) as rss_seen.id
    feed_id           TEXT NOT NULL REFERENCES rss_feeds(id),
    guid              TEXT NOT NULL,
    title             TEXT NOT NULL DEFAULT '',
    url               TEXT NOT NULL DEFAULT '',   -- Permalink (preserves #fragment!)
    author            TEXT NOT NULL DEFAULT '',
    published_ms      INTEGER NOT NULL,           -- Publisher date, else first fetched_ms (preserved across updates)
    fetched_ms        INTEGER NOT NULL,           -- First local retrieval timestamp
    snippet           TEXT NOT NULL DEFAULT '',   -- Compact single-line excerpt (<= 240 chars)
    body_text         TEXT NOT NULL DEFAULT '',   -- Clean plain text extracted from RichDoc (for FTS5 & agents)
    raw_content       TEXT,                       -- Original publisher body before HTML narrowing (NULL if empty)
    content_type      TEXT NOT NULL DEFAULT 'text/html',
    base_url          TEXT NOT NULL DEFAULT '',   -- Effective base URL for relative link/image/media resolution
    reader_doc_json   TEXT NOT NULL DEFAULT '',   -- Cached RichDoc JSON (DocMode::Reader)
    original_doc_json TEXT,                       -- Lazily built RichDoc JSON (DocMode::Original, on first V toggle)
    doc_version       INTEGER NOT NULL DEFAULT 0, -- Stamped with rich_html::DOC_VERSION; rebuilt from raw_content when stale
    seen              INTEGER NOT NULL DEFAULT 0, -- Local projection kept in sync with rss_seen.seen
    UNIQUE(feed_id, guid)
);

CREATE INDEX idx_rss_articles_queue ON rss_articles(seen, published_ms ASC, id ASC);
CREATE INDEX idx_rss_articles_order ON rss_articles(published_ms ASC, id ASC);
CREATE INDEX idx_rss_articles_feed  ON rss_articles(feed_id, seen, published_ms ASC, id ASC);
```

#### Local-Only FTS5 & View State (`LocalOnly`, `hidden_from_agent: true`)
```sql
CREATE TABLE rss_articles_fts_map (
    rowid_id   INTEGER PRIMARY KEY AUTOINCREMENT,
    article_id TEXT NOT NULL UNIQUE
);

CREATE VIRTUAL TABLE rss_articles_fts USING fts5(
    title,
    author,
    feed_title,
    body_text,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TABLE rss_local_prefs (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
```
- `rss_articles_fts`, `rss_articles_fts_map`, all `rss_articles_fts_*` shadow tables, and `rss_local_prefs` are added to `UNCONDITIONALLY_DENIED_TABLES` in `crates/storage/src/query.rs`.
- `rss_local_prefs` stores `articles_filter` (default `"@unseen"`) so clearing or editing the queue filter survives app restarts locally.

### 3.3 Declarative Sync Integration (`crates/storage/src/sync_meta.rs`)
1. Register `"rss_feeds"` and `"rss_seen"` in `REPLICATED_TABLE_ORDER` (neither has foreign-key dependencies on the other, so out-of-order batches converge cleanly).
2. **`post_apply_lww_projection` hooks**:
   - On `"rss_seen"` apply: if `rss_articles` exists and `"seen"` won with integer `seen_val`, immediately execute `UPDATE rss_articles SET seen = ?1 WHERE id = ?2`.
   - On `"rss_feeds"` apply: if `rss_feed_state` exists and `"subscribed"` won with value `1`, upsert `rss_feed_state` (`INSERT ... VALUES (?1, 0, -1) ON CONFLICT(feed_id) DO UPDATE SET requested_seq = requested_seq + 1`) so newly peer-added or re-subscribed feeds fetch automatically on this device without any local gesture.
3. **Host wakeup**: When `SyncEvent::RemoteApplied { touched_tables }` contains `"rss_feeds"` or `"rss_seen"`, the desktop / Android host invokes `rss_engine.notify_remote_sync()`, refreshing open RSS panels and kicking the `RefreshWorker`.
4. **Large OPML `SyncTx` Chunking**: Because a single `SyncBatch` has a `256 KiB` compressed cap (`MAX_SINGLE_BATCH_COMPRESSED_BYTES`), OPML imports exceeding `200` newly-subscribed feeds commit local SQLite writes and sync batches in chunks of `<= 200` feeds per `SyncTx` while tracking the full imported `Vec<feed_id>` for the single 10-second `[Undo]` alert (and rolling back cleanly on validation/parse error before any write begins).
5. **Derived `DOC_VERSION` Rebuild**: When opening an article whose `doc_version < rich_html::DOC_VERSION` (or during an incremental background pass on startup), `RssEngine` re-projects `raw_content` (using `content_type` and `base_url`) into fresh `reader_doc_json`, clears `original_doc_json`, updates `body_text` + `rss_articles_fts`, and stamps `doc_version = rich_html::DOC_VERSION` — zero network requests required.

---

## 4. Universal Semantic UI Brick & `ListView` Extensions

Following [DESIGN.md §3](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/rss/docs/DESIGN.md#L92-L105), we add **zero RSS-only chrome** and introduce only two small, reusable extensions across existing bricks:

### 1. `DocBlock::Media` inside `Brick::RichDocument` *(reusable for RSS, Files, Telegram, Mail)*
```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MediaKind {
    Video,
    Audio,
}

// Added variant on DocBlock in crates/core/src/ui.rs:
DocBlock::Media {
    /// Stable per-block identifier (hash of stream URL + index) for playback coordination.
    media_id: String,
    kind: MediaKind,
    /// Validated public http(s) media stream URL.
    src_url: String,
    /// Optional declared MIME type (e.g. "video/mp4", "audio/mpeg").
    mime_type: Option<String>,
    /// Optional poster image hash & locally cached path (populated via shared image cache).
    poster_hash: Option<String>,
    poster_url: Option<String>,
    poster_local_path: Option<String>,
    /// Optional natural or HTML-declared aspect hints.
    width: Option<u16>,
    height: Option<u16>,
    /// Browser playback hints from `<video>` / `<audio>`.
    autoplay: bool,
    muted: bool,
    looping: bool,
    /// Fallback label if platform cannot decode or stream fails (degrades to clickable link).
    fallback_label: String,
}
```
- **Visual anatomy (strictly monochrome light)**:
  - **Video**: `1px` hairline-bordered `#F5F5F5` box (capped cleanly inside column width, max height `320pt`/`320dp`, aspect-ratio preserved from HTML hints → poster dimensions → player natural dimensions → `16:9` fallback) with poster image painted until playing (and again when paused/ended), followed immediately beneath by a compact monochrome **transport strip** (`Play` / `Pause` button, scrubbable hairline progress bar with `2px` `#111111` ink fill, and `MM:SS / MM:SS` tabular monospace counter).
  - **Audio**: Transport strip alone (no box), wearing a quiet `1px` `#E0E0E0` border and `#FAFAFA` inset wash.
  - **Silent looping clip (`autoplay && muted`)**: Plays silently whenever its box intersects the visible viewport, pauses when scrolled off-screen; clicking/tapping toggles manual pause/resume (manually paused clips stay held until clicked again).
  - **Unplayable / stream failure**: Cleanly replaces the player surface with a monochrome clickable link (`Open video ↗` / `Open audio ↗`) opening `src_url` in the OS browser.

### 2. `TagKind::Date` in `ListView` Query Grammar *(reusable for RSS, Mail, Notes, Calendar)*
- Extends `crates/core/src/listview/{model,query,autocomplete}.rs` with `TagKind::Date`, parsing `@date:VALUE`, `@date=VALUE`, `@date>VALUE`, `@date>=VALUE`, `@date<VALUE`, `@date<=VALUE` (plus `@not:date...`).
- Accepts `YYYY-MM-DD`, `YYYY-MM`, `YYYY`, `today`, and `yesterday` with non-blocking inline syntax diagnostics (e.g. invalid calendar dates highlight cleanly in Vermilion without crashing).
- Server-backed SQLite queries (`rss.articles`) translate parsed date predicates directly into half-open UTC/local-day millisecond bounds on `a.published_ms`, while setting `server_matched = true` and `server_ordered = true` on returned `ListRow`s.

### 3. Actionable Global Alert Variants (`crates/core/src/state/types.rs`)
```rust
GlobalAlertAction::UndoRssUnsubscribe { feed_ids: Vec<String> },
GlobalAlertAction::UndoRssOpmlImport { feed_ids: Vec<String> },
```
- Shown on the right of the single Bottom Action Bar for **10 seconds** (zero ephemeral text toasts), with a 1-click/tap **`Undo`** action.

---

## 5. Panels, Navigation, Filtering & Actions

All panels follow [DESIGN.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/rss/docs/DESIGN.md): zero per-panel titlebars/eyebrow labels, all panel actions in the Bottom Action Bar, Preview actions on desktop use `Shift+<key>` (`Focused › Preview`), and `⌘W` / Fold `×` closes cleanly.

### 1. `rss.articles` (`arg = "" | "<initial_filter>"`, width `5u`, Launcher root **`RSS`**)
- **Bricks**: `Header` (`RSS` + compact inline stats: `<N> unseen`, optional `Refreshing…` while active) + `ListView`.
- **Ordering**: Strictly **oldest-first** (`a.published_ms ASC, a.id ASC`), preserving source order (`server_ordered = true`) even when searching so the reading queue never jumps or flickers during background refreshes.
- **Default & Persistent Filter**:
  - Bare root (`arg = ""`) initializes from `rss_local_prefs['articles_filter']` (defaulting to `"@unseen"` on first launch). Editing the filter updates `rss_local_prefs['articles_filter']`.
  - Parameterized opens (e.g., clicking a feed in `rss.feeds` or `Feed` action from an article → `arg = "@unseen @feed_id:<feed_id>"`) use that explicit filter without clobbering the root reading queue's persisted filter.
  - Restoring a persisted `rss.articles` panel + child `rss.article` across app restart restores the exact filter (including empty `""`) and **never** auto-marks the restored article seen.
- **`ListView` Filter Grammar & FTS5**:
  - `@unseen` (`a.seen = 0`), `@seen` (`a.seen = 1`), `@not:unseen` / `@not:seen`
  - `@feed:<title>` (dynamic autocomplete from subscribed feed display titles)
  - `@feed_id:<id>` (exact feed identity — disambiguates feeds sharing identical titles!)
  - `@author:<name>` (dynamic autocomplete from authors of subscribed feeds)
  - `@date` (`=`, `:`, `>`, `>=`, `<`, `<=`)
  - Free-text terms route through `rss_articles_fts` (matching title, author, feed title, and full plain-text article body) intersected with `f.subscribed = 1` and active `@tag` predicates.
- **Row Layout** (single-line sanitized via `sanitize_single_line`):
  - Signal Blue dot (`Tone::Signal`) when `seen == 0`; title (bold monochrome when unseen, regular when seen); subtitle: `<feed_title>` · `<author>` (when non-empty); right meta: compact date (`Aug 28`, `14:05`, or `2025-11-03`).
- **Auto-Mark Seen & Post-Mutation Retention**:
  - Opening/focusing (`⏎` / double-click / tapping already-previewed row) or clicking a row to preview marks it seen immediately.
  - Stepping with keyboard arrows (`↓`/`↑`/`j`/`k`) starts a `650ms` smart preview dwell timer (`AUTO_READ_DWELL_MS`); moving off the row before `650ms` cancels the timer without marking seen.
  - Newly marked-seen rows stay retained under the cursor in `@unseen` until the cursor moves (zero flicker during background refresh!).
- **Actions**:
  - `R` Mark Read *(when cursor or marked batch has ≥1 unseen article; directional post-removal advance when batch-marking or moving away)*
  - `U` Toggle Unread *(marks unseen if seen, or seen if unseen; works on cursor or marked batch; cancels any pending auto-read dwell on that article)*
  - `F` Feeds *(opens `rss.feeds`)*
  - `⇧⌘R` Refresh *(queues immediate sequential refresh of all subscribed feeds)*
- **Zero-Subscription Empty State**: Concise monochrome prompt + `Add Feed` (`A`) and `Import OPML` (`O`) actions.

### 2. `rss.article` (`arg = "<article_id>"`, width `6u`)
- **Bricks**:
  - `Header` (article title, wrapping cleanly across up to 3 lines)
  - `Meta` (Feed → navigable `rss.articles` with `@unseen @feed_id:<feed_id>`, Author when present, Published timestamp, Original URL host)
  - `RichDocument` (default **`DocMode::Reader`**; includes native inline images and `DocBlock::Media` video/audio blocks; selectable prose everywhere)
- **Empty-Body Fallback**: When a feed entry supplies no body/summary text, renders a quiet prose note: *"This feed has no article text. Press O to read the original on the web."*
- **Deleted/Unsubscribed Guard**: If the article's feed is unsubscribed or missing, displays *"Article unavailable — this feed may have been removed"* with zero crash.
- **Actions** *(Preview uses `Shift+<key>` on desktop)*:
  - `O` / `⇧O` Show Original *(opens article `url` in OS browser; omitted if article has no valid `http`/`https` permalink)*
  - `U` / `⇧U` Toggle Unread *(reverts `seen` immediately without closing the article, and suppresses re-auto-marking until the user navigates away and back)*
  - `V` / `⇧V` Toggle Reader ↔ Original View *(lazily builds `original_doc_json` on first toggle)*
  - `F` / `⇧F` Feed *(opens `rss.articles` filtered to `@unseen @feed_id:<feed_id>`)*
  - `Y` Play / Pause *(shown when the article contains ≥1 `DocBlock::Media` block; controls the active or first media clip)*

### 3. `rss.feeds` (`arg = ""`, width `5u`, Launcher root **`Feeds`**)
- **Bricks**: `Header` (`Feeds` + `<N> subscribed` + optional `<M> failed` in `Tone::Alert` when `M > 0`) + `ListView`.
- **Ordering**: Alphabetical by display title (`COALESCE(NULLIF(s.fetched_title, ''), NULLIF(f.title, ''), f.url) COLLATE NOCASE ASC, f.id ASC`).
- **Filter**: Plain text across feed title & URL + `@failed` (`s.error <> ''`).
- **Row Layout**:
  - Title = feed display title; badge = `<unseen>` when `> 0`; subtitle = feed URL (or Vermilion error summary when `error != ""`); right meta = relative last-checked time (`3m ago`, `never`, or `refreshing…`).
  - Clicking/opening a feed opens `rss.articles` filtered to `@unseen @feed_id:<feed_id>`.
- **Actions**:
  - `A` Add Feed *(opens `rss.add_feed`)*
  - `O` Import OPML *(opens `rss.import`)*
  - `R` / `⇧⌘R` Refresh *(queues refresh of all subscribed feeds — or only marked feeds if `markedCount > 0`)*
  - `C` Articles *(opens `rss.articles`)*
  - `D` / `#` Unsubscribe *(soft-unsubscribes cursor or marked batch including hidden marks, advances cursor directionally, raises 10s Bottom Bar `[Undo]` alert)*

### 4. `rss.add_feed` (`arg = ""`, width `5u`)
- **Bricks**:
  - `Header` (`Add Feed`)
  - `Form`:
    - `Feed or Site URL` (`TextLine`, placeholder `"https://example.com or feed URL"`)
  - Conditional `Text` callout (inline status `"Checking URL…"` or Vermilion validation/discovery error)
  - Conditional `ListView` (shown **only** when site auto-discovery returns `> 1` alternate feed links: displays each discovered feed's title, format badge `Atom`/`RSS`/`JSON`, and URL; selecting one or batch-marking subscribes immediately).
- **Flow**:
  - Pressing `⏎` or **`Subscribe`** (`S`):
    1. Normalizes input (if scheme omitted and looks like a valid host such as `grumpy.website`, tries `https://grumpy.website`; rejects non-`http`/`https` schemes and embedded credentials).
    2. Checks if already actively subscribed → shows `"Already subscribed to this feed"` inline.
    3. Fetches URL with SSRF guard:
       - If response parses as a valid RSS / Atom / JSON Feed → subscribes immediately (saving initial feed title & articles right away, avoiding a redundant double-fetch!), and opens `rss.articles` filtered to `@unseen @feed_id:<id>`.
       - Else if response is HTML → extracts `<link rel="alternate">` feed links:
         - `0` found → inline error `"No RSS, Atom, or JSON feed found at this address"`.
         - `1` found → subscribes to that canonical feed URL automatically and opens its articles!
         - `>1` found → shows inline selectable list so user clicks/picks the desired feed(s).
- **Actions**: `S` / `⏎` Subscribe, `F` Feeds.

### 5. `rss.import` (`arg = ""`, width `5u`)
- **Bricks**:
  - `Header` (`Import OPML`)
  - `Form`:
    - `OPML File Path or XML` (`TextLine` / multiline-pasteable input, placeholder `"~/Downloads/feeds.opml or paste <opml>…</opml>"`)
  - `Text` callout for progress (`Reading…` / `Importing…`), Vermilion error, or completion summary (`"42 feeds imported · 3 already subscribed · 1 skipped"`).
- **Input Detection**:
  - If trimmed input starts with `<` (or `<?xml` / `<opml` after optional BOM), parse directly as pasted OPML XML text (works seamlessly on Galaxy Fold 8 and macOS without a file picker!).
  - Otherwise expand `~/` against home dir and read local file asynchronously off the UI thread (capped at `2 MiB + 1` bytes).
- **Actions**: `O` / `⏎` Import, `F` Feeds.

### 6. Deep Links & Launcher Integration
- `superapp://panel/rss.articles`, `superapp://panel/rss.articles/<filter>`, `superapp://panel/rss.article/<article_id>`, `superapp://panel/rss.feeds`, `superapp://panel/rss.add_feed`, `superapp://panel/rss.import`.
- Launcher (`⌘K` / `+`) lists `RSS` and `Feeds` roots plus dynamic search hits for subscribed feed titles (jumping straight to `@unseen @feed_id:<id>`) and FTS5-matched recent articles.

---

## 6. Feed Parsing, Auto-Discovery, OPML & Refresh Worker Invariants

### 6.1 Pure-Rust Bounded Feed Parser (`crates/rss/src/parse.rs`)
Built directly on workspace-cached `quick-xml`, `serde_json`, `chrono`, and `encoding_rs` (zero new external Cargo crates required; 100% offline buildable):
- **Supported formats**:
  - **RSS 2.0** (`<rss><channel><item>`) including `content:encoded`, `dc:creator`, `dc:date`, `atom:link`, `guid`, `pubDate`, `description`.
  - **RSS 1.0 / RDF** (`<rdf:RDF><channel>` + `<item>`).
  - **Atom 1.0** (`<feed><entry>`) including `xml:base`, `content` (`type="html"|"xhtml"|"text"`), `summary`, `link[@rel="alternate"]`, `author/name`, `published` / `updated`, `id`.
  - **JSON Feed 1.0 / 1.1** (`version`, `title`, `home_page_url`, `authors`/`author`, `items[]` with `id`, `url`, `title`, `content_html`, `content_text`, `summary`, `date_published`, `date_modified`, `authors`).
- **Character Encoding**: Detects BOM, HTTP `Content-Type` charset, or XML `encoding="..."` declaration via `encoding_rs` before parsing.
- **Hard Safety Caps**: Rejects `<!DOCTYPE ...>` / entity expansion attacks; caps feed payload at `8 MiB`, XML nesting depth at `128`, and entry count per fetch at `5,000`.
- **Content Precedence & Plain-Text Safety**:
  - Full content (`content:encoded`, `atom:content`, `content_html`) always takes precedence over `description` / `summary`.
  - Atom plain text (`type="text"` or omitted) and JSON Feed `content_text` are escaped literally (never interpreted as HTML tags!).
  - Empty feeds (0 items) are valid and succeed without error.
- **Link, Fragment & Base URL Rules**:
  - Only `http://` and `https://` links without embedded userinfo are accepted.
  - Article `url` retains `#fragment`; effective `base_url` is article `url` if non-empty, else `xml:base` resolved against the final post-redirect feed URL.
- **Author & Title Rules**:
  - Entry author falls back to feed-level author(s); RSS `<author>` email/name quirks handled cleanly; title strips HTML entities/tags and collapses whitespace (fallback `"Untitled article"`).
- **Stable GUID Fallback**:
  1. Publisher `<guid>` / `<id>` (trimmed, non-empty).
  2. Else alternate permalink `url` (retaining `#fragment` so fragment-keyed entries remain distinct across refreshes!).
  3. Else `"content:" + sha256_hex(title + "\n" + published_ms_opt + "\n" + raw_content)` — deterministic across refreshes and distinguishing even untitled ID-less items without depending on fetch time.
- **Date Parsing**: Supports RFC 2822, RFC 3339 / ISO 8601, and common loose publisher date formats; missing or unparseable dates use first local `fetched_ms` and are **never** overwritten on later refreshes.

### 6.2 Site URL Auto-Discovery (`crates/rss/src/discover.rs`)
- Inspects up to the first `512 KiB` of an HTML response using `crates/rich-html`'s bounded tokenizer.
- Extracts `<link>` tags inside `<head>` (or top of document) where `rel` token list contains `alternate` (case-insensitive) and `type` matches `application/rss+xml`, `application/atom+xml`, `application/feed+json`, `application/json` (when `href` suggests a feed), or `text/xml`/`application/xml` (when paired with `alternate`).
- Resolves relative `href`s against `<base href>` or the final post-redirect page URL, canonicalizes and deduplicates URLs, rejects non-public/SSRF targets, and caps results at 16 candidates ordered Atom → RSS → JSON Feed.

### 6.3 OPML Importer (`crates/rss/src/opml.rs`)
- Carries forward every hardened v1 guarantee:
  - Hard `2 MiB` UTF-8 cap (`MAX_OPML = 2 << 20`), strips UTF-8 BOM.
  - Rejects `<!DOCTYPE ...>` and incomplete documents lacking `<opml>` + `<body>` or nesting > `128`.
  - Tries strict `quick-xml` parse first; on failure, applies targeted attribute repair (`\"` → `&quot;`, bare `&` → `&amp;`, `<` inside attribute values → `&lt;`, leaving comments/CDATA/tag structure intact) and re-parses structurally.
  - Skips `isComment="true"` subtrees, flattens nested folders, uses `title` → `text` → hostname fallback, deduplicates by canonical `feed_url`, counts `added` / `existing` / `skipped`, and re-activates previously unsubscribed feeds (`subscribed = 0 → 1`) while preserving cached articles and read marks.

### 6.4 Single Sequential `RefreshWorker` (`crates/rss/src/engine.rs`)
- **Strictly one worker task** sharing one `reqwest::Client` pool across all subscriptions (zero per-feed tasks/sockets; handles 500+ imported feeds with constant file descriptors).
- **Scheduling Query**:
  ```sql
  SELECT f.id, f.url,
         COALESCE(s.etag, ''), COALESCE(s.last_modified, ''),
         s.checked_ms,
         COALESCE(s.requested_seq, 0), COALESCE(s.completed_seq, -1)
    FROM rss_feeds f
    LEFT JOIN rss_feed_state s ON s.feed_id = f.id
   WHERE f.subscribed = 1
   ORDER BY (COALESCE(s.requested_seq, 0) != COALESCE(s.completed_seq, -1)) DESC,
            s.checked_ms ASC NULLS FIRST,
            f.id ASC
   LIMIT 1
  ```
  - Feeds with `requested_seq != completed_seq` (manual Refresh, newly subscribed, or peer-synced) ALWAYS run before sleeping periodic timers.
  - Otherwise, if `now_ms - checked_ms < 15 * 60 * 1000`, worker sleeps until the earliest deadline or an explicit kick (`tokio::sync::Notify`).
  - When zero feeds are subscribed, the same single worker sleeps until kicked (never despawned/respawned into overlapping requests).
- **HTTP & SSRF Rules**:
  - `Accept: application/atom+xml, application/rss+xml, application/feed+json, application/xml, text/xml;q=0.9, */*;q=0.5`.
  - Sends `If-None-Match` and `If-Modified-Since` when cached; `304 Not Modified` clears `error`, updates `checked_ms` and `completed_seq`, and keeps articles untouched.
  - Manual redirect loop (max `5` hops) resolving DNS and verifying **every IP is publicly routable** (`crates/rich-html::resolve_public_target` — rejecting loopback, RFC 1918, link-local, CGNAT, IPv6 ULA; dev `test-harness` supports explicit host-override map like Mail).
  - `30s` total timeout, streaming byte counter aborting above `8 MiB`, `User-Agent: SuperappRSS/2.0`.
  - Runs parsing & HTML→`RichDoc` conversion on `tokio::task::spawn_blocking` completely outside SQLite write transactions.
- **Atomic Ingest**:
  - Acquires write tx only after parse completes; re-checks `SELECT subscribed FROM rss_feeds WHERE id = ?1`. If `subscribed = 0`, discards response silently!
  - Updates `rss_feed_state` (`fetched_title`, `checked_ms`, `error`, `etag`, `last_modified`, `completed_seq = requested_seq`).
  - Upserts each article into `rss_articles` (`ON CONFLICT(feed_id, guid) DO UPDATE SET title, url, author, snippet, body_text, raw_content, content_type, base_url, reader_doc_json, original_doc_json = NULL, doc_version` — explicitly preserving `published_ms`, `fetched_ms`, and `seen`), initializes `seen` on insert from `COALESCE((SELECT seen FROM rss_seen WHERE id = ?1), 0)`, and updates `rss_articles_fts`.
  - On storage error, backs off `30s` to prevent a hot retry loop.

---

## 7. Shared HTML Engine, Remote Images & Native GPU-Safe Media Playback

### 7.1 `crates/rich-html` Extraction & RSS Extensions
Lift `crates/mail/src/html/*` and `crates/mail/src/images.rs` into `crates/rich-html` so Mail and RSS share one tested, battle-hardened HTML and image stack:
1. **`base_url: Option<&str>` Resolution**:
   - `parse_html(raw_html, mode, base_url, resolver)` resolves relative URLs on `<a href>`, `<img src>`, `<video src/poster>`, `<source src>`, and `<audio src>` using `url::Url::join(base)` BEFORE scheme/SSRF allowlist checks.
   - Mail passes `base_url = None` (zero behavioral change for Mail!).
   - RSS passes `base_url = Some(&article.base_url)`.
2. **`<video>` & `<audio>` Narrowing (`DocBlock::Media`)**:
   - Remove `video`, `audio`, `source` from the dropped-tag list (keeping `<track>` dropped and nested fallback HTML only used if no playable HTTP(S) source exists).
   - Source selection rules (carrying forward v1 CR-017 review lessons):
     - Gather `<video src>` / `<audio src>` and child `<source src type>` elements resolved against `base_url`, accepting ONLY `http://` and `https://` without userinfo.
     - Rank candidate sources by broad native container support across macOS `AVPlayer` and Android `MediaPlayer`:
       - Video preference: `video/mp4` (`.mp4`, `.m4v`) → `video/quicktime` (`.mov`) → `application/vnd.apple.mpegurl` (`.m3u8`) → `video/webm` (`.webm`) → unknown. When `type` is omitted, infer from URL path extension so a bare `.webm` does not beat a following `.mp4`!
       - Audio preference: `audio/mpeg` (`.mp3`) → `audio/mp4`/`audio/aac` (`.m4a`, `.aac`) → `audio/wav` (`.wav`) → `audio/flac` (`.flac`) → `audio/ogg` (`.ogg`, `.opus`).
     - Extract `poster` (resolved against `base_url` and queued through the shared SSRF-safe remote image proxy!), `width`/`height` hints, and boolean attributes `autoplay`, `muted`, `loop`.
     - Cap to `<= 16` media blocks per document; excess media degrade to links.
3. **Shared Remote Image Cache**:
   - Reuses `crates/rich-html`'s SSRF-safe public-HTTP image proxy (DNS-pinned, magic-byte raster check, `<= 2x2` tracker filter, `1600px` / `4 MP` downscale, `128 MiB` disk LRU cache under `data_dir/cache/images/`). Both article images and `<video poster>` thumbnails populate through this single pipeline.

### 7.2 Native GPU-Safe Media Playback Coordinator
Every media surface renders **inside** the host's GPU scene graph (zero floating `AVPlayerLayer` / `SurfaceView` OS windows) so **120 FPS Overview zoom (`⌘O` / pinch)**, Sidebar slides, and panel clipping stay 100% locked with zero visual desync.

#### Behavioral Invariants (Identical on macOS & Fold 8)
1. **Zero Prefetch Before Play**: Interactive `<video>` and `<audio>` blocks NEVER open a network connection or instantiate a native decoder until the user presses **Play** (or `Y`). Only `autoplay && muted` clips start automatically when their box is on-screen.
2. **Strict One-at-a-Time Focus**: Pressing Play on any interactive video/audio pauses any other playing interactive media across all panels and Loci. Silent `autoplay && muted` loops stand outside this exclusive lock so an animated diagram doesn't stop an audio clip.
3. **Bounded Active Players & Idle Release**:
   - At most **3** active/silent native players exist concurrently across all open readings (LRU eviction pauses & releases the oldest when exceeded).
   - Pausing a clip, scrolling its box wholly out of the panel viewport, switching away from its Locus, or closing its panel **immediately releases the native player handle** while saving `resume_at_ms` in the coordinator — eliminating macOS `AVPlayer` idle stalls and Android hardware codec exhaustion. Pressing Play again seeks straight to `resume_at_ms`.
   - Scrubbing the hairline seeks immediately (if currently playing) or updates `resume_at_ms` (if paused).
4. **SSRF Pre-Flight & Graceful Degradation**:
   - Before handing any `src_url` to `AVPlayer` or `MediaPlayer`, the coordinator runs `resolve_public_target(&src_url)` (blocking private/loopback/link-local hosts; supporting `test-harness` mock overrides).
   - If the OS reports unsupported format or a fatal playback/network error during active load, the block transitions cleanly in-place to a clickable monochrome link (`Open video ↗` / `Open audio ↗`) rather than leaving a broken player.

#### Platform Implementations
- **macOS Desktop (`crates/desktop/src/media_player.rs`)**:
  - Uses `AVPlayer` + `AVPlayerItem` + `AVPlayerItemVideoOutput` (`kCVPixelBufferPixelFormatType_32BGRA`) via Objective-C FFI (reusing existing `objc`/`cocoa` crates + linking system `AVFoundation`, `CoreMedia`, `CoreVideo` frameworks — zero third-party C/FFmpeg build deps!).
  - A frame-paced poll timer (~30–60Hz while playing, zero ticks when idle!) checks `hasNewPixelBufferForItemTime:`, copies the BGRA `CVPixelBuffer` into an `Arc<gpui::RenderImage>` (`ImageFormat::Bgra8`), updates current position/duration, and notifies GPUI to repaint.
  - Because the video frame is a standard `RenderImage` inside GPUI's Metal scene, `ScaledSubtree` + 4-tap RGSS Overview zoom scales live video at 120 FPS automatically!
  - Audio-only blocks instantiate `AVPlayer` without `AVPlayerItemVideoOutput` and beat position updates at 4Hz while playing.
- **Android Galaxy Fold 8 (`android/app/src/main/java/dev/superapp/v2/MediaPlayback.kt` + `RichDocumentBrick.kt`)**:
  - Uses built-in Android SDK `android.media.MediaPlayer` (supports MP4/H.264/HEVC/WebM/MP3/AAC/FLAC/Ogg/Opus natively with zero extra Gradle deps — 100% offline-compatible!).
  - Video renders onto Jetpack Compose's built-in **`AndroidEmbeddedExternalSurface`** (`TextureView`-backed Compose `RenderNode`), which participates cleanly in Compose `placeWithLayer` GPU scaling and `RoundedCornerShape` clipping during Overview zoom at 120 FPS.
  - Visibility tracking uses `Modifier.onGloballyPositioned` + viewport intersection to pause/release off-screen clips and auto-resume visible `autoplay muted` clips; `Activity.onPause` pauses interactive playback cleanly.

---

## 8. Agents, Panel Context & Custom Panels Integration

### 8.1 Declarative `RSS_APP` (`crates/core/src/registry.rs`)
- Registers `rss_feeds`, `rss_feed_state`, `rss_articles`, and `rss_seen` as documented read-only tables in `AppRegistry` (plus hidden internal tables `rss_articles_fts`, `rss_articles_fts_map`, `rss_local_prefs`).
- Agent system-prompt guidance:
  - Query subscribed feeds & refresh errors via `sql.query` joining `rss_feeds` + `rss_feed_state`.
  - Query unread/recent articles via `sql.query` joining `rss_articles` + `rss_feeds` (`WHERE f.subscribed = 1 AND a.seen = 0 ORDER BY a.published_ms ASC LIMIT 30`), reading `body_text` or using `rss.read_article` when long articles exceed `sql.query`'s `64 KiB` cap.
  - Link directly to articles and feeds with `[Title](superapp://panel/rss.article/<article_id>)` and `[Feed](superapp://panel/rss.articles/@unseen%20@feed_id:<feed_id>)`.

### 8.2 Agent Actions (`AppActionSpec`)

| Action | Gate | Lane | Input | Behavior & Result |
|---|---|---|---|---|
| `rss.subscribe` | `AutoRun` | `BackgroundWorker` | `{ url }` | Validates & normalizes URL; supports direct feed URL or site auto-discovery. If 1 feed found, subscribes via `SyncTx`, ingests initial articles, returns `{ status: "subscribed", feed_id, title, url, article_count, panel_link }`. If multiple feeds discovered, returns `{ status: "choices", candidates: [{ title, url, format }] }` without subscribing blindly. |
| `rss.unsubscribe` | `AutoRun` | `BackgroundWorker` | `{ feed_id }` | Soft-unsubscribes (`subscribed = 0`) via `SyncTx` (reversible; preserves local cache & read marks). Returns `{ feed_id, title, subscribed: false }`. |
| `rss.mark_seen` | `AutoRun` | `BackgroundWorker` | `{ article_ids?, feed_id?, seen }` | Marks explicit `article_ids` (or all cached articles of `feed_id`) as seen (`true`) or unseen (`false`) via `SyncTx` into `rss_seen` + projects `rss_articles.seen`. Returns `{ updated_count, seen }`. |
| `rss.refresh` | `AutoRun` | `BackgroundWorker` | `{ feed_id? }` | Increments `requested_seq` for one subscribed feed or all subscribed feeds and kicks `RefreshWorker`. Returns `{ queued_feeds }`. |
| `rss.read_article` | `AutoRun` | `BackgroundWorker` | `{ article_id, offset? }` | Paginated UTF-8 reader (`64 KiB`/page) over `body_text` for long articles exceeding `sql.query`'s byte cap. Returns `{ article_id, feed_id, feed_title, title, author, url, published_ms, seen, body_text, offset, total_bytes, next_offset, panel_link }`. |
| `rss.import_opml` | `AskApproval` | `BackgroundWorker` | `{ opml_xml }` | Pre-parses OPML (2 MiB cap) and pauses on inline Allow/Refuse card showing exact feed count & sample URLs. On Allow: imports via chunked `SyncTx`, kicks `RefreshWorker`, returns `{ added, existing, skipped }`. |

- **FIFO Write Fence (`RssEngine::after_local_writes()`)**: Awaited before executing any Agent or Custom Panel `sql.query` or resolving `rss.*` tool results (mirroring `MailEngine::after_local_writes()`), guaranteeing immediate read-your-writes consistency.

### 8.3 Panel Context (`⌘I` / `⇧⌘A`)
- `rss.articles`: exposes active filter query, highlighted `article_id`, unread count, and backing SQL query (`SELECT a.id, f.id AS feed_id, COALESCE(NULLIF(s.fetched_title,''), NULLIF(f.title,''), f.url) AS feed_title, a.title, a.author, a.published_ms, a.seen, a.url FROM rss_articles a JOIN rss_feeds f ON f.id = a.feed_id LEFT JOIN rss_feed_state s ON s.feed_id = f.id WHERE f.subscribed = 1 ... ORDER BY a.published_ms ASC, a.id ASC LIMIT 50`).
- `rss.article`: exposes `article_id`, `feed_id`, `feed_title`, `title`, `author`, `url`, `published_ms`, `seen`, `mode` (`reader`/`original`), bounded excerpt, and backing SQL query (`SELECT id, feed_id, title, author, url, published_ms, seen, body_text FROM rss_articles WHERE id = '<id>'`).
- `rss.feeds`: exposes active filter, highlighted `feed_id`, subscribed/failed counts, and backing SQL query.

---

## 9. Implementation Milestones & Verification Plan

| Milestone | Scope | Verification Gate |
|---|---|---|
| **M1 — Shared HTML, RSS Engine & Sync** | Extract `crates/rich-html` (Mail + RSS shared HTML/image proxy + `base_url` + `<video>`/`<audio>` extraction), build `crates/rss` (`parse`, `discover`, `opml`, `db`, `engine`), `crates/rss-test-support`, wire `crates/storage` (`REPLICATED_TABLE_ORDER`, `post_apply_lww_projection`, FTS deny list), register `RSS_APP` in `registry.rs`. | `verify_schema_parity` + `verify_sync_schema_parity`, RSS/Atom/JSON Feed/RDF + OPML + site-discovery unit tests, single-worker 200-feed sequential & conditional-304 tests, SSRF redirect-hop tests, multi-device `rss_feeds` & pre-arriving `rss_seen` E2EE convergence tests, `DOC_VERSION` rebuild test, Mail regression suite green. |
| **M2 — Core Panels, `DocBlock::Media` & Agent Actions** | `crates/core` (`rss_model.rs`, `apps/rss.rs`, `state/rss_ops.rs`, `DocBlock::Media`, `TagKind::Date`, 10s Undo alerts, `superapp://panel/rss.*`, Launcher roots + search, Agent action wiring). | Headless E2E suite covering oldest-first `@unseen` queue, archive clear, `@feed`/`@feed_id`/`@author`/`@date`/FTS5 search, dwell vs click auto-mark seen, `U`/`R` toggle & batch, post-mutation retention, session restore without marking seen, Add Feed + multi-feed auto-discovery, OPML path & pasted XML + Undo, Unsubscribe + Undo, Panel Context & Agent actions; `cargo test --workspace`. |
| **M3 — macOS GPUI Desktop & Native Media** | `crates/desktop` (`shell/rss_host.rs`, `SyncEvent::RemoteApplied`, `render_rich.rs` `DocBlock::Media`, `media_player.rs` `AVPlayer` + `AVPlayerItemVideoOutput` -> `Arc<RenderImage>` coordinator with one-at-a-time + idle release + SSRF guard + link fallback). | Desktop GPUI E2E tests (queue, reader, Reader/Original `V`, `O` original, inline video poster/play/pause/scrub/autoplay-muted/unplayable-link fallback, audio strip, Add Feed, OPML import, Unsubscribe Undo), `cargo clippy --workspace --all-targets -- -D warnings`, `--bench-overview >= 60 FPS` (including open article with live video). |
| **M4 — Android Galaxy Fold 8 Parity** | `crates/android-jni` (`RssEngine` mount, `DocBlock::Media` & RSS actions serialization), `android/` (`RichDocumentBrick.kt` `DocBlock::Media`, `MediaPlayback.kt` SDK `MediaPlayer` + `AndroidEmbeddedExternalSurface`, `SnapshotCodec.kt`, Cover `1×4u` & Inner `2×4u` parity, golden snapshot tests). | Offline cross-compile `aarch64-linux-android --offline`, `:app:testDebugUnitTest :app:assembleDebug --offline --no-daemon` (0 Kotlin warnings), cold-launch + Cover/Inner/Overview verification on `SM_F971B` (`R3GL70B5D3N`). |
| **M5 — Cross-Model Review & Hardening** | Independent Claude + Codex review rounds (zero open P0/P1), `scripts/verify.sh --full`, live verification with real RSS/Atom/JSON feeds (`grumpy.website` video clip, multi-feed site discovery, OPML import, Mac ↔ Fold 8 E2EE sync of subscriptions & read marks). | Full verification suite pass, zero warnings, ready for PR. |
