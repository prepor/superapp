# Superapp v2 — Mail Client Specification

> **Status**: Draft awaiting approval before M1 implementation.
> **Companion doc**: [DESIGN.md](file:///Users/andrey.rudenko/code/superapp/docs/DESIGN.md) (all layout, monochrome, Preview, Sidebar, Overview, 60/120 FPS, and Android Fold 8 laws apply unchanged).

---

## 1. Product Scope & Confirmed Decisions

### In Scope (v1 of Mail)
- **Providers**:
  - **Gmail** via native **Gmail REST API v1** (OAuth 2.0 PKCE).
  - **Fastmail** via native **JMAP** (RFC 8620 / 8621, API token).
  - Multiple accounts unified in one Inbox by default, filterable per account (`@account:<name>`).
- **5-Folder Unified Model**: `Inbox`, `Archive`, `Sent`, `Spam`, `Trash`, plus **server-synced Drafts** (resumable seamlessly across macOS and Galaxy Fold 8; servers are the sole source of truth).
- **HTML Rendering — Native Dual Mode + Browser Escape Hatch (Zero Embedded WebView)**:
  - Shared pure-Rust bounded HTML → `RichDoc` pipeline modeled directly on **Omamail** (`tree` bounded tokenizer + `policy` defense-in-depth + `reader` semantic rebuild + `original` native styled boxes/cards/columns/WCAG 3:1 contrast), rendered natively in **GPUI Metal** (macOS) and **Jetpack Compose** (Fold 8) so **120 FPS Overview zoom (`⌘O` / pinch)** never breaks.
  - **Reader View (default)**: Clean Swiss monochrome typography (headings, prose, links, lists, inline/remote images, data tables, collapsible quotes, attachments).
  - **Original View (`V` toggle)**: Preserves sender cards/filled boxes, CTA buttons/pills, alignment, readable colors (WCAG ≥ 3.0:1 against `#FFFFFF`), and 2–3 column newsletter grids using native GPUI/Compose boxes.
  - **Browser Escape Hatch (`O`)**: Opens sanitized HTML (with `cid:` attachments inlined and strict CSP) in the OS browser for rare complex receipts/boarding passes.
- **Remote Images**: Auto-downloaded and displayed by default through a safe Rust public-HTTP image proxy (SSRF protection, `<= 25px²` tracking-pixel filter, magic-byte validation, off-thread downscale, disk LRU cache).
- **Compose & Rich Reply / Forward**: `From` account/alias picker, `To`, optional `Cc`, `Subject`, plain-text body (panel-local undo + macOS shortcuts), file attachments, and **automatic debounced sync to server Drafts**. Replying to or forwarding a **rich HTML email** preserves the sanitized original HTML, inline `cid:` images, and (for Forward) original attachments intact as proper `multipart/mixed` → `multipart/related` → `multipart/alternative` MIME + JMAP parts, with an expandable preview below the plain-text editor and cross-device server-draft round-tripping.
- **Undo-Send**: **10-second delay window** surfaced via Superapp's persistent **Actionable Global Alert** in the Bottom Action Bar (`"Sending to … in 9s [Undo]"` — zero ephemeral toasts).
- **1-Click `List-Unsubscribe`**: RFC 8058 `POST List-Unsubscribe=One-Click`, with fallback to `mailto:` draft or browser link.
- **`mailto:` Default Handler**: Registered on both macOS and Android (Fold 8) to open a prefilled `mail.draft` panel.
- **Fast Search**: SQLite **FTS5** instant search across subject, sender, recipients, plain-text body, and attachment names, integrated with `ListView` `@tag` filtering.

### Explicitly Out of Scope
- Inline `.ics` calendar invite RSVP (appear as ordinary attachments if present).
- Snooze.
- OS notifications (macOS / Android).
- Custom Mac ↔ Fold 8 sync protocol (Gmail/Fastmail servers are the source of truth).
- Rich-HTML / WYSIWYG compose editor (compose is plain-text + attachments).
- Dark mode (Superapp v2 is strictly monochrome light).
- IMAP/SMTP (architecture uses a `MailProvider` trait so IMAP can be added later if ever wanted).

---

## 2. Workspace & Runtime Architecture

`superapp-core` remains **100% pure, deterministic, zero-I/O Rust** (only optional `serde`). All real mail I/O, networking, SQLite, MIME, and HTML parsing live in a new shared Rust workspace crate `crates/mail` consumed identically by both macOS desktop and Android JNI:

```
crates/core          Pure ShellState, Universal UI bricks (incl. RichDocument & Form), ListView, Effects, headless tests
crates/mail          Shared Rust Mail Engine: SQLite + FTS5, Omamail-based bounded HTML -> RichDoc engine, RFC 5322 MIME + rich reply/forward,
                     Gmail REST + OAuth2 PKCE, Fastmail JMAP, public-HTTP image proxy/cache, Outbox/10s undo-send, Unsubscribe
crates/desktop       macOS GPUI 0.2.2 + Metal: renders bricks, hosts superapp-mail, Keychain, OAuth loopback, mailto:, file picker
crates/android-jni   Fold 8 JNI bridge: hosts superapp-mail, bridges commands/snapshots & async wakeups to Kotlin
android/             Fold 8 Jetpack Compose: renders bricks, Custom Tabs OAuth, Keystore token store, SAF file picker, mailto: Intent
```

### Optimistic Mutations & Isolated Effects Flow
1. Every user mutation in `crates/core` (Archive, Trash, Spam, Read/Unread, Star, Send, Cancel Send, Save Draft, Unsubscribe, Sync, Add/Remove Account) updates `MailCache` optimistically and emits a typed `Effect` into `EffectLog`.
2. The host shell (`desktop` or `android-jni`) drains pending `Effect`s and dispatches them to `crates/mail`'s background Tokio runtime.
3. `crates/mail` writes immediately to local SQLite (WAL mode) + `pending_ops` queue, executes the Gmail/Fastmail HTTP call asynchronously with retry/backoff, updates SQLite on completion, and emits a `MailEvent` that refreshes `core`'s `MailCache` and wakes the UI thread (`cx.notify()` on GPUI; lightweight JNI revision listener on Android).
4. Any network/auth failure calls `EffectLog::mark_failed(effect_id, reason)`, automatically raising an actionable **Global Alert** in the Bottom Action Bar (`Retry` / inspect in `system.effects`).

---

## 3. Universal Semantic UI Brick Extensions

Following [DESIGN.md §3](file:///Users/andrey.rudenko/code/superapp/docs/DESIGN.md#L89-L102), we add **only two general-purpose, cross-app reusable bricks** plus a backwards-compatible extension to `FeedEntry` (zero bespoke Mail-only chrome):

### 1. `Brick::RichDocument(RichDoc)` *(reusable for Mail, RSS, Markdown, Docs)*
```rust
pub struct RichDoc {
    pub mode: DocMode,          // Reader | Original
    pub fallback_note: Option<String>, // e.g. "Simplified for speed · Press O to open in browser"
    pub blocks: Vec<DocBlock>,
}

pub enum DocBlock {
    Paragraph { align: Align, spans: Vec<InlineSpan> },
    Heading { level: u8, spans: Vec<InlineSpan> },
    Quote {
        toggle_id: String,
        collapsed_label: Option<String>,
        expanded: bool,
        blocks: Vec<DocBlock>,
    },
    List { ordered: bool, items: Vec<Vec<DocBlock>> },
    CodeBlock { text: String },
    Rule,
    Image {
        hash: String,
        local_path: Option<String>, // populated once cached on disk
        alt: String,
        width: Option<u16>,
        height: Option<u16>,
        link: Option<String>,
        is_avatar: bool,
    },
    Table {
        headers: Vec<Vec<InlineSpan>>,
        rows: Vec<Vec<Vec<InlineSpan>>>,
    },
    /// Original View native styled box (Omamail <omamail-box> equivalent, zero WebView).
    Card {
        bg: Option<u32>,     // 0xRRGGBB, light-safe
        border: Option<u32>,
        padding_px: u8,
        radius_px: u8,
        blocks: Vec<DocBlock>,
    },
    /// Original View 2–3 column newsletter row (auto-stacks vertically on narrow 4u panels).
    Columns { cols: Vec<Vec<DocBlock>> },
    /// CTA button link (monochrome bordered pill in Reader; contrast-safe fill in Original).
    ButtonLink {
        label: String,
        href: String,
        bg: Option<u32>,
        fg: Option<u32>,
        align: Align,
    },
}

pub enum InlineSpan {
    Text {
        text: String,
        bold: bool,
        italic: bool,
        underline: bool,
        strike: bool,
        code: bool,
        color: Option<u32>, // None in Reader View; WCAG >= 3.0:1 clamped in Original View
        link: Option<String>,
    },
    InlineImage { hash: String, local_path: Option<String>, alt: String, width: u16, height: u16 },
    LineBreak,
}
```
- **Selection & Links**: All text remains selectable by default (`SelectableText` on macOS, `SelectionContainer` on Android); clicking/tapping links opens in OS browser (`http`/`https`) or spawns `mail.draft` (`mailto:`).
- **Overview Zoom**: Every `DocBlock` paints via native GPUI Metal (`ScaledSubtree`) and Compose GPU layers — zero native overlay views, guaranteed 120 FPS zoom.

### 2. `Brick::Form(Vec<FormField>)` *(reusable for Compose, Account Setup, Settings, Contacts)*
```rust
pub enum FormField {
    Select {
        id: String,
        label: String,
        selected_value: String,
        options: Vec<SelectOption>, // { value, label, detail }
    },
    TextLine {
        id: String,
        label: String,
        value: String,
        placeholder: String,
        secret: bool,
        suggestions: Vec<String>,   // e.g. recipient address autocomplete
    },
    AttachmentList {
        id: String,
        items: Vec<AttachmentChip>, // { id, filename, mime, size_bytes, downloaded, removable }
        can_add: bool,
    },
}
```
- Uses `EditableText` (full macOS editing shortcuts + painted caret) on desktop and `BasicTextField` on Fold 8.

### 3. `FeedEntry` Extension *(existing Brick #5)*
Add optional fields (defaulting empty/`false` for all existing apps):
- `rich_body: Option<RichDoc>` (rendered instead of plain `body` when present)
- `collapsed: bool` + `preview_snippet: String` (collapsed 1-line summary for earlier messages in a thread; click/tap/`⏎` expands)
- `recipients_summary: Option<String>` (e.g. `to me, alex@…`)
- `attachments: Vec<AttachmentChip>`

---

## 4. Panels, Navigation & Actions

All panels obey `DESIGN.md` (zero per-panel titlebars/eyebrows, actions live exclusively in the Bottom Action Bar, Preview actions use `Shift+<key>` on desktop).

### 1. `mail.inbox` (`arg = "inbox" | "archive" | "sent" | "spam" | "trash" | "drafts"`, width `5u`)
- **Bricks**: `Header` (folder name + unread / sync status stats) + `ListView`.
- **Unified 5-Folder Navigation**:
  - Default `arg = "inbox"` shows unified Inbox across Gmail + Fastmail.
  - Switch folders in-place via `@in:archive`, `@in:sent`, `@in:spam`, `@in:trash`, `@in:drafts` OR via the `Folder` action (`G`), OR launch any folder directly into its own Locus/Sidebar from `⌘K` Launcher.
- **`ListView` Filter Tags**:
  - `@unread`, `@starred`, `@has:attachment`, `@draft`
  - `@in:<folder>`, `@account:<alias-or-email>`, `@from:<sender>`, `@to:<recipient>`
  - Free-text query routes through SQLite **FTS5** for instant body/subject/sender/attachment matching.
- **Row Layout**: Blue unread dot (`Tone::Signal`), sender + thread count `(3)` + star + attachment clip, subject + snippet, relative timestamp, compact account label when >1 account exists.
- **Actions**:
  - `C` Compose (`mail.draft / new`)
  - `E` Archive (batch or cursor; directional post-archive advance)
  - `R` Toggle Read/Unread
  - `S` Toggle Star
  - `!` Report Spam
  - `#` Move to Trash (`Tone::Alert` for permanent delete when already in Trash/Spam)
  - `G` Switch Folder
  - `⇧⌘R` Sync Now
- **Zero-Account Empty State**: Shows concise prompt + `Add Gmail` / `Add Fastmail` actions opening `mail.accounts`.

### 2. `mail.thread` (`arg = "<thread_id>"`, width `6u`)
- **Bricks**: `Header` (subject + message count) + `Meta` (From → `contacts.card`, To/Cc, Account, Folder) + `Feed` (chronological messages with `RichDocument` bodies + `AttachmentChip` strips).
- **Thread Ergonomics**:
  - Earlier read messages collapse cleanly to 1-line summaries; newest or unread messages open expanded.
  - Quoted reply blocks inside each message start collapsed (`… Show quoted text`); click/tap toggles.
  - Attachment chips click/tap to download (if not yet cached) and open with OS handler (`NSWorkspace.open` / Android `FileProvider` `ACTION_VIEW`).
- **Actions** *(Preview uses `Shift+<key>` on desktop)*:
  - `R` / `⇧R` Reply (`mail.draft / reply:<last_msg_id>`)
  - `A` / `⇧A` Reply All (`mail.draft / reply_all:<last_msg_id>`)
  - `F` / `⇧F` Forward (`mail.draft / forward:<last_msg_id>`)
  - `E` / `⇧E` Archive (directional post-archive advance in parent `mail.inbox`!)
  - `U` / `⇧U` Toggle Unread
  - `S` / `⇧S` Toggle Star
  - `V` / `⇧V` Toggle Reader ↔ Original View
  - `O` / `⇧O` Open Original HTML in Browser
  - `X` Unsubscribe *(shown ONLY when a message in the thread has a `List-Unsubscribe` header)*
  - `#` Trash / `!` Spam

### 3. `mail.draft` (`arg = "new" | "reply:<msg_id>" | "reply_all:<msg_id>" | "forward:<msg_id>" | "draft:<draft_id>" | "mailto:<encoded>"`, width `6u`)
- **Bricks**:
  - `Header` (`New Message` / `Reply` / `Forward` + draft sync badge: `Draft`, `Syncing…`, `Saved`, `Sending in 8s…`)
  - `Form`:
    - `From` (`Select` across all accounts & aliases; replies auto-select the receiving alias)
    - `To` (`TextLine` with comma-separated recipient autocomplete from local mail history)
    - `Cc` (`TextLine`, optional)
    - `Subject` (`TextLine`)
    - `Attachments` (`AttachmentList` with `+ Attach` and `×` remove)
  - `Editor` (plain-text body backed by `LocalUndoStack` `⌘Z`/`⇧⌘Z`).
- **Server Drafts Auto-Save**:
  - Debounced `1.5s` after edits (and immediately on blur/panel close) → persists to SQLite `drafts` and syncs to server Drafts (`Gmail Drafts` / `Fastmail $draft`), updating `remote_draft_id` cleanly without creating duplicates.
- **10-Second Undo-Send**:
  - `⌘⏎` / `Send` locks the draft (`state = queued_send`, `send_after_ms = now + 10_000`), closes or marks the draft read-only, and pushes an actionable **Global Alert** (`"Sending to <to> in 10s… [Undo]"`).
  - Clicking `Undo` cancels the scheduled outbox job before any network send and reopens the editable `mail.draft` panel.
  - Once the 10s window elapses, `crates/mail` transmits via Gmail/Fastmail, reconciles `Sent`, removes the server draft, and logs the completed `Effect`.
- **Actions**: `⌘⏎` Send, `⇧⌘A` Attach File, `⌘⌫` Discard Draft (`Tone::Alert` — removes local + server draft).

### 4. `mail.accounts` (`arg = ""`, width `5u`) & `mail.account_setup` (`arg = "gmail" | "fastmail"`, width `5u`)
- Opened via Launcher (`Mail · Accounts`), Help modal, or empty-inbox CTA.
- Lists connected Gmail & Fastmail accounts, sync status, last sync time, and discovered aliases.
- Actions: `Add Gmail` (OAuth2 PKCE), `Add Fastmail` (API token form), `Sync Now`, `Disconnect` (`Tone::Alert` — revokes/clears local tokens + DB rows for that account).

---

## 5. HTML → `RichDoc` Rendering & Image Pipeline

### Parsing & Hard Limits (`crates/mail/src/html/`) — Omamail-Based Pure-Rust Engine
- **Engine**: Clean-room pure-Rust bounded HTML tokenizer + tree builder + policy/CSS declaration parser + Reader/Original projectors modeled directly on **Omamail** (`tree.rs`, `policy.rs`, `reader.rs`, `original.rs`) — zero heavy browser/html5ever dependency bloat.
- **Safety Caps**:
  - `MAX_HTML_IN = 16 MiB` (rejected/truncated cleanly before parse), `MAX_DOM_NODES = 100_000`, `MAX_DOM_DEPTH = 128`, `MAX_ATTRS_PER_TAG = 1_024`
  - **Double-decoded entity & CSS escape defense**: Decodes HTML entities twice on URLs/styles, strips CSS `/*...*/` comments and `\hex` escapes before declaration parsing, and strips invisible/zero-width Unicode filler (`U+00AD`, `U+034F`, `U+200B..U+200F`, `U+2060..U+2064`, `U+FEFF`) used in newsletter preheaders.
  - **Original View complexity guard**: if input has `> 120 KiB` text, `> 2,500` elements, `> 60` tables, or table nesting depth `> 4`, automatically render in **Reader View** with `fallback_note = Some("Simplified for speed · Press O to open in browser")`.
- **Dropped Subtrees**: `<script>`, `<noscript>`, `<iframe>`, `<frame>`, `<object>`, `<embed>`, `<svg>`, `<canvas>`, `<head>`, `<title>`, `<meta>`, `<link>`, `<input>`, `<select>`, `<textarea>`, `<button>` (non-link form controls).
- **Hidden/Noise Removal**:
  - Drops `display:none`, `visibility:hidden`, `opacity:0`, `mso-hide:all`, `overflow:hidden` + zero height/width, and hidden preheader blocks (`font-size:0` with no sized child).
  - Drops tracking pixels (`width <= 2 && height <= 2` or `width * height <= 25px²`).
  - Allows ONLY `http://`, `https://`, `mailto:` link schemes (`javascript:`, `data:`, `file:` drop `href`, keeping visible text).
- **Quote Collapsing**: Detects `.gmail_quote`, `blockquote[type="cite"]`, Outlook `#divRplyFwdMsg` / top-border reply dividers, and top-level `<blockquote>` replies into collapsed `DocBlock::Quote`.
- **Dual Projection**:
  - **Reader View (default)**: Unwraps layout tables; keeps genuine data tables (`2..=8` cols, inline-only concise cells ≤ 320 chars) as `DocBlock::Table`; strips sender colors/fonts/backgrounds to pure monochrome; preserves headings, lists, links, code, rules, and content images.
  - **Original View (`V`)**: Maps painted/bordered container cells/divs to `DocBlock::Card`, styled link pills to `DocBlock::ButtonLink`, 2–3 column newsletter rows to `DocBlock::Columns` (stacked vertically when panel width `< 420pt`), preserves alignment and text/fill colors with **WCAG 2.1 contrast ratio ≥ 3.0:1** clamping against the effective light background (preventing invisible white-on-white text).
- **Cached Derived Parsing**: Both `reader_doc_json` and `original_doc_json` (lazily built on first `V` toggle) are stored in SQLite with a `doc_version: u32` stamp so parser improvements automatically rebuild cached docs from `body_html_raw`.

### Browser Escape Hatch (`O`)
- Sanitizes `body_html_raw` with strict allowlist (no scripts, event handlers, iframes, objects, `<meta http-equiv="refresh">`, `javascript:`), prepends `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src https: http: data:; style-src 'unsafe-inline';">`, inlines cached `cid:` parts as `data:` URIs, writes a `0600` temp `.html` in cache dir, and opens in OS browser.

### Public-HTTP Remote Image Proxy (`crates/mail/src/images.rs`)
- **Inline `cid:` images**: Extracted during MIME ingest into `cache/attachments/` and resolved immediately without network calls.
- **Remote `http(s):` images**: Auto-fetched in background on thread open (max 6 concurrent fetches, deduplicated by SHA-256 URL hash):
  - **SSRF Guard**: Resolves DNS first and rejects loopback, RFC 1918, link-local (`169.254.0.0/16`), CGNAT (`100.64.0.0/10`), IPv6 ULA/link-local/loopback; allows up to 3 redirects with re-validation on every hop.
  - **Decoding & Downscaling**: 10s timeout, 12 MiB cap, magic-byte check (PNG/JPEG/GIF/WebP/BMP only — rejects SVG/HTML). Decodes off-UI-thread via `image` crate, discards decoded images `<= 2×2` px (unsized tracking pixels), downscales `> 1600px` wide or `> 4 MP` to fit `<= 1600px` / `<= 4 MP`, writes to disk LRU cache (`cache/images/<hash>`, 128 MiB cap), and notifies UI to paint.

---

## 6. Provider Protocols

### A. Gmail (Native Gmail REST API v1)
- **Auth**: OAuth 2.0 Authorization Code + **PKCE (S256)**.
  - Scopes: `gmail.modify`, `gmail.settings.basic`, `openid`, `email`, `profile`.
  - macOS: System browser + ephemeral loopback redirect `http://127.0.0.1:<port>/callback`.
  - Android (Fold 8): Chrome Custom Tabs + custom redirect URI `dev.superapp.v2:/oauth2redirect`.
  - Tokens stored strictly in **macOS Keychain** / **Android Keystore (`EncryptedSharedPreferences`)** — never in SQLite.
- **5-Folder Label Mapping**:
  - `Inbox`: `INBOX` (excluding `SPAM`/`TRASH`)
  - `Sent`: `SENT`
  - `Spam`: `SPAM`
  - `Trash`: `TRASH`
  - `Archive`: non-`INBOX`, non-`SPAM`, non-`TRASH`, non-`DRAFT`
  - Mutations: Archive removes `INBOX` (`threads.modify`); Read/Star toggle `UNREAD`/`STARRED`; Spam adds `SPAM` + removes `INBOX`; Trash calls `threads.trash`; Permanent Delete calls `threads.delete`.
- **Sync**:
  - Initial: `users.settings.sendAs.list` (aliases) + `users.threads.list` (200 Inbox + 100 Archive + 100 Sent + 50 Drafts + 50 Spam/Trash, lazy-load older on demand) + parallel `users.threads.get?format=full`; stores latest `historyId`.
  - Incremental: `users.history.list?startHistoryId=...` every 30s in foreground (plus on resume, manual sync, and post-mutation); `404` expired cursor falls back cleanly to windowed resync.
- **Drafts & Send**: `users.drafts.create` / `update` / `delete` / `send` (RFC 5322 MIME base64url with `threadId`, `In-Reply-To`, `References`). Attachments fetched lazily on demand via `users.messages.attachments.get`.

### B. Fastmail (Native JMAP RFC 8620 / 8621)
- **Auth**: Fastmail API token (`Authorization: Bearer <token>`, stored in OS Keychain / Keystore) against `https://api.fastmail.com/jmap/session` to discover `apiUrl`, `uploadUrl`, `downloadUrl`, and `accountId`.
- **5-Folder Role Mapping** (from `Mailbox/get`):
  - `inbox` → Inbox, `archive` → Archive, `sent` → Sent, `junk` → Spam, `trash` → Trash, `drafts` → server Drafts.
- **Sync**:
  - Initial: Batched `/jmap/api/` call: `Mailbox/get` + `Identity/get` (aliases) + `Email/query` (`receivedAt desc`, limit 200) → back-referenced `Thread/get` + `Email/get` (`htmlBody`, `textBody`, `bodyValues`, `attachments`, `headers`, `keywords`, `mailboxIds`), persisting `emailState` / `mailboxState`.
  - Incremental: Batched `Email/changes(sinceState)` → back-referenced `Email/get` for `created` + `updated`, removing `destroyed`. `cannotCalculateChanges` falls back to windowed `Email/query`.
- **Actions**: `Email/set` updates `mailboxIds` (Archive/Spam/Trash/Inbox) and `keywords` (`$seen`, `$flagged`) or `destroy` (permanent delete).
- **Drafts & Send**:
  - Attachments uploaded to `uploadUrl` → `blobId`.
  - Draft update: Single atomic `Email/set` creating updated `$draft` email in `drafts` mailbox and destroying prior `remote_draft_id`.
  - Send (after 10s Undo-Send): Single JMAP request with `Email/set` + `EmailSubmission/set` (`identityId`, `emailId`, `onSuccessUpdateEmail` moving to `Sent` and removing `$draft`).

### C. 1-Click `List-Unsubscribe` & `mailto:`
- **Unsubscribe**: Parses `List-Unsubscribe` and `List-Unsubscribe-Post` headers at ingest.
  1. If `List-Unsubscribe-Post: List-Unsubscribe=One-Click` and an `https://` URI exists → sends RFC 8058 `POST` (`Content-Type: application/x-www-form-urlencoded`, body `List-Unsubscribe=One-Click`) via `crates/mail`, records in `EffectLog`.
  2. Else if `mailto:` URI exists → opens prefilled `mail.draft`.
  3. Else if `https://` URI exists → opens in OS browser.
- **`mailto:`**: RFC 6068 parser (`to`, `cc`, `subject`, `body`, percent-decoding) creates a `mail.draft` panel in a new Locus.
  - macOS: `CFBundleURLTypes` (`mailto`) + `NSAppleEventManager` (`kAEGetURL`) in `crates/desktop/src/macos.rs` + "Set as Default Mail App" helper.
  - Android: `<intent-filter>` (`ACTION_SENDTO` + `ACTION_VIEW`, `scheme="mailto"`) in `AndroidManifest.xml` routed via `MainActivity` → `CoreCommand::OpenMailto`.

---

## 7. SQLite Schema & Local Storage

Location:
- macOS: `~/Library/Application Support/dev.superapp.v2/mail.db` (`cache/images/`, `cache/attachments/`, `cache/html_tmp/`)
- Android: `<filesDir>/mail.db` (`<cacheDir>/images/`, `<cacheDir>/attachments/`, `<cacheDir>/html_tmp/`)

Pragmas: `journal_mode = WAL`, `foreign_keys = ON`, `synchronous = NORMAL`.

| Table | Purpose & Key Columns |
|---|---|
| `accounts` | `id`, `provider` (`gmail`\|`fastmail`), `email`, `display_name`, `api_url`, `upload_url`, `download_url`, `remote_account_id`, `sync_cursor`, `folder_map_json`, `last_synced_at`, `last_error` |
| `aliases` | `id`, `account_id`, `remote_id`, `email`, `display_name`, `is_default` |
| `threads` | `id`, `account_id`, `remote_thread_id`, `folder`, `subject`, `snippet`, `participants_json`, `last_message_at`, `unread`, `starred`, `has_attachments`, `message_count`, `has_draft` |
| `messages` | `id`, `thread_id`, `account_id`, `remote_message_id`, `rfc_message_id`, `in_reply_to`, `references_hdr`, `from_name`, `from_email`, `to_json`, `cc_json`, `date_ms`, `is_unread`, `is_starred`, `is_draft`, `body_plain`, `body_html_raw`, `reader_doc_json`, `original_doc_json`, `doc_version`, `list_unsubscribe`, `list_unsubscribe_post` |
| `attachments` | `id`, `message_id`, `part_id`, `content_id`, `filename`, `mime_type`, `size_bytes`, `is_inline`, `local_path` |
| `drafts` | `id`, `account_id`, `alias_id`, `remote_draft_id`, `thread_id`, `in_reply_to`, `references_hdr`, `to_addrs`, `cc_addrs`, `subject`, `body_plain`, `attachments_json`, `updated_at`, `synced_at`, `state`, `send_after_ms`, `last_error` |
| `pending_ops` | `id`, `account_id`, `op_type`, `payload_json`, `effect_id`, `created_at`, `attempts`, `next_retry_at`, `last_error` |
| `images` | `url_hash` (PK), `url`, `local_path`, `width`, `height`, `size_bytes`, `status`, `last_accessed_at` |
| `messages_fts` | SQLite **FTS5** virtual table indexing `subject`, `from_name`, `from_email`, `to_text`, `body_plain`, `attachment_names` (maintained by triggers) |

*Bonus*: `Panel Context` (`⌘I`) on `mail.inbox` and `mail.thread` reports the real SQLite queries executed, and `SQL Explorer` (`sql.tables`) can inspect the live mail database directly.

---

## 8. Implementation Milestones

Each milestone compiles cleanly with zero warnings (`clippy -D warnings`, Kotlin `allWarningsAsErrors`), passes all unit/headless tests, and runs on both macOS and Galaxy Fold 8:

1. **M1 — `crates/mail` Foundation, Bricks & Dual HTML Pipeline**:
   - Create `crates/mail` with SQLite + FTS5 migrations and `html5ever` + `simplecss` → `RichDoc` (Reader + Original) parser with fixture tests (Gmail, Outlook, newsletters, tables, quotes, trackers, contrast clamping).
   - Add `Brick::RichDocument`, `Brick::Form`, and `FeedEntry` extensions across `crates/core`, `crates/desktop` (GPUI), and `crates/android-jni` + `android/` (Compose).
   - Connect `mail.inbox` / `mail.thread` / `mail.draft` to `MailStore` (keeping deterministic demo fixtures for `--headless` & unit tests).
2. **M2 — Fastmail JMAP End-to-End (First Live Provider)**:
   - Implement `mail.accounts` + `mail.account_setup`, OS credential bridges (macOS Keychain, Android Keystore), background Tokio worker, Fastmail JMAP session/delta sync, 5-folder actions, aliases, attachment download, and `pending_ops` retry with Global Alerts.
3. **M3 — Gmail REST API v1 + OAuth2 PKCE**:
   - Implement OAuth2 PKCE (macOS loopback + Fold 8 Custom Tabs redirect), Gmail initial + `historyId` incremental sync, 5-folder label mutations, `sendAs` aliases, and attachment downloads.
4. **M4 — Compose, Server-Synced Drafts & 10s Undo-Send**:
   - Wire full `mail.draft` (`From` alias picker, `To`/`Cc` autocomplete, `Subject`, body, file picker on macOS & Fold 8 SAF), debounced server Drafts sync for both Gmail and Fastmail, and 10-second Undo-Send via persistent Global Alert.
5. **M5 — Remote Image Proxy, Browser Escape Hatch, Unsubscribe & `mailto:`**:
   - Implement SSRF-safe public-HTTP image fetcher/downscaler/LRU cache + live GPU image painting in GPUI and Compose.
   - Implement `O` "Open Original HTML in Browser", `X` 1-click `List-Unsubscribe`, and macOS/Android `mailto:` handlers.
6. **M6 — Performance & End-to-End Verification**:
   - Verify 60/120 FPS Overview zoom (`--bench-overview` + Fold 8 live check) with image-rich HTML threads, offline mutation recovery, cross-device draft sync, and full macOS + Fold 8 verification bar.
