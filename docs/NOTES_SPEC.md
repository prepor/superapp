# Superapp v2 — Notes App Specification

> **Status**: Draft awaiting approval before M1 implementation.
> **Companion docs**: [DESIGN.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/notes/docs/DESIGN.md) (monochrome light, Preview, Sidebar, Overview, 60/120 FPS, Fold 8 parity), [MAIL_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/notes/docs/MAIL_SPEC.md), [AGENTS_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/notes/docs/AGENTS_SPEC.md), [SYNC_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/notes/docs/SYNC_SPEC.md), [CUSTOM_PANELS_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/notes/docs/CUSTOM_PANELS_SPEC.md), [TESTING.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/notes/docs/TESTING.md).

---

## 1. Product Scope & Confirmed Decisions

Notes brings fast, local-first, E2EE-synced plain-Markdown note taking into Superapp v2 — carrying forward v1's radical minimalism (*flat list, derived title from first non-empty line, autosave-only, CodeMirror-style Markdown source editor*) while aligning cleanly with v2's unified `superapp.db`, Cloudflare DO E2EE sync, `ListView` + Preview model, native `RichDocument` rendering, Agents, and Android Galaxy Fold 8 parity.

### Confirmed Decisions (In Scope for v1 of Notes)
1. **DB-Backed Synced Notes Only (Files Decoupled)**:
   - Notes live in unified `superapp.db` (`notes` table), completely independent of filesystem directories.
   - Disk file editing (`notes_draft` + explicit `Cmd+S` save from v1) is intentionally deferred until the v2 Files app is built; the upgraded `Brick::Editor` is designed cleanly as a reusable semantic brick so Files can mount it directly later.
2. **Flat List & Derived Title (v1 Minimalism)**:
   - Flat collection (`notes.list`) ordered most recently edited first (`updated_ms DESC, id DESC`).
   - **No separate title field**: title is derived automatically from the first non-empty line of the body with leading Markdown `#` markers stripped, trimmed, capped at 100 chars, falling back to `"Untitled"`.
   - Instant SQLite **FTS5** search across titles and full bodies inside `ListView` + dynamic note search in `⌘K` Launcher.
   - *(Note: No folders, notebooks, pins, inline `#tags`, Archive state, or `[[wiki-links]]` in v1 — keeping the surface ultra-clean; internal `superapp://panel/notes.editor/<id>` links work automatically in Read mode and Agent replies.)*
3. **CodeMirror-Style Markdown Source Editor + Optional Read Toggle (`V`)**:
   - **Source Mode (default everywhere, including Preview)**: Plain Markdown with **visible delimiters** — bold (`**...**`), italic (`*...*`), normal-size bold headings (`# ...`), and muted monochrome grey (`dim`) for inline/fenced code, blockquotes, links, and strikethrough. Zero syntax highlighting inside fenced code blocks; zero line-height/metric shift between plain and styled spans.
   - Parsed using real CommonMark + strikethrough byte offsets (`pulldown-cmark`, `default-features = false`) so escapes (`\*`), `snake_case`, nested `**bold *italic***`, code boundaries, and Unicode stay 100% exact across macOS and Android.
   - **Read / Rendered Toggle (`V` / `⇧V` in Preview)**: Toggles between the live Markdown source editor and native `Brick::RichDocument` (`parse_markdown_to_rich_doc`) for clean prose reading, GFM tables, and clickable links (`https://`, `mailto:`, `superapp://panel/...`).
4. **Autosave-Only + Durable Flush**:
   - No manual Save button. Edits (including local undo/redo) coalesce via debounced background writes (`250ms` idle / `1.5s` max-wait ceiling) with a quiet inline status indicator (`Saving…` → `Saved`).
   - Immediate flush on panel close (`⌘W` / `×`), mode toggle, Panel Context capture, app background (`onPause` / `resignActive`), and graceful app quit (`Cmd+Q`).
5. **Two-Stage Delete & Recovery (Trash + 10s Bottom Bar Undo Alert)**:
   - Because v2 intentionally omits global workspace `Cmd+Z`:
     - **Move to Trash (`#` / `D`)**: Soft-moves note(s) to Trash (`trashed_ms`), closes open editors of trashed notes, advances list cursor/Preview directionally, and raises a **10-second actionable Global Alert** in the Bottom Action Bar (`"Moved 1 note to Trash [Undo]"`).
     - **Trash View (`@in:trash` / `G` toggle)**: Lists trashed notes (newest trashed first) with **`Restore` (`R`)**, **`Delete Forever` (`#`, 2-step inline confirm)**, and **`Empty Trash` (2-step inline confirm)**.
     - **Permanent Delete (`deleted_ms` tombstone)**: Irreversibly scrubs `title = ''` and `body = ''`, purges `notes_fts`, syncs the tombstone across devices via `LwwColumns`, and hides behind `crates/storage/src/query.rs`'s unbypassable CSPRNG `TEMP VIEW` guard.
6. **256 KiB Note Size Limit & E2EE Multi-Device Sync**:
   - Hard body limit: **`256 KiB` (`262_144` UTF-8 bytes, ~40,000 words)** — fits comfortably within `SyncOp`'s `384 KiB` uncompressed / `256 KiB` compressed limit with zero sync relay or wire-protocol changes.
   - Synced declaratively via `SyncTablePolicy::LwwColumns` over the existing Cloudflare DO E2EE relay (`crates/storage` + `crates/sync`).
7. **Agents & Custom Panels Integration**:
   - Declarative `NOTES_APP` in `AppRegistry`: agents discover and read notes via `sql.query` (with a `notes.read` 64 KiB paginated helper for notes exceeding `sql.query`'s 64 KiB cap).
   - **Approval Gates**:
     - `AutoRun`: `notes.create`, `notes.read`, `notes.update` (with optimistic `revision` CAS), `notes.trash`, `notes.restore`.
     - `AskApproval`: `notes.permanent_delete` (inline Allow/Refuse card displaying note title & snippet).
   - Full `⌘I` / `⇧⌘A` Panel Context and `superapp.sql` / `superapp.action` access from Custom Panels.
8. **Desktop (macOS GPUI) + Android Galaxy Fold 8 Parity**:
   - Shared pure Rust core + `crates/notes` engine + CommonMark span parser; identical capabilities on macOS GPUI and Fold 8 Compose (`1×4u` Cover & `2×4u` Inner, 60/120 FPS Overview zoom).

### Explicitly Out of Scope (v1 of Notes)
- Disk file editing (`notes_draft`) — deferred to the v2 Files app, reusing `Brick::Editor`.
- Folders, notebooks, pins, inline `#tags`, Archive state, or `[[wiki-links]]`.
- Embedded images / binary attachments (E2EE sync v1 omits R2 blob replication).
- WYSIWYG rich-text editing or fenced-code language syntax highlighting.
- Character-level collaborative CRDT text merging (per-column LWW, matching `SYNC_SPEC.md` §1).
- External vault/app import or export (Obsidian, Apple Notes, Markdown folder sync).

---

## 2. Workspace & Crate Architecture

`superapp-core` remains **100% pure, deterministic, zero-I/O Rust** (adding `pulldown-cmark` with `default-features = false` — pure Rust, zero C deps, already in local cargo cache — so both macOS and Android share one CommonMark span parser). All SQLite I/O, FTS5 indexing, debounced write coalescing, and shutdown flushing live in a new shared workspace crate `crates/notes`:

```text
crates/core          Pure ShellState, NOTES_APP AppDescriptor (schema/actions/panels),
                     notes_model.rs, apps/notes.rs, state/notes_ops.rs,
                     CommonMark source span parser (`markdown_source_spans`),
                     DocumentUndoStack, upgraded Brick::Editor (Document mode + spans),
                     GlobalAlertAction::RestoreTrashedNotes, superapp://panel/notes.* links

crates/storage       Adds "notes" to REPLICATED_TABLE_ORDER, post_apply_lww_projection
                     (scrub on tombstone + notes FTS dirty flag), CSPRNG TEMP VIEW guard
                     on `notes` (WHERE deleted_ms IS NULL) + unconditional deny on `notes_fts*`
                     and `notes_local_state`, schema & sync parity verification

crates/notes         Shared Rust Notes Engine (identical on macOS Desktop & Android JNI):
                     - db.rs: NotesDb migrations (app_migrations('notes') = 1), SyncTx CRUD,
                       revision hash verification, FTS5 search & incremental maintenance
                     - engine.rs: Tokio worker, per-note debounced autosave coalescer
                       (250ms idle / 1.5s max-wait), immediate flush-on-close & shutdown barrier,
                       after_local_writes() FIFO fence, notify_external_db_change() sync hook,
                       10s Trash Undo alert timer, NotesEvent channel waking UI

crates/desktop       Mounts NotesEngine (shell/notes_host.rs), wires SyncEvent::RemoteApplied
                     and Cmd+Q/window-close flush, upgrades EditableText (Document presentation,
                     merged CommonMark + selection highlights, caret-following auto-scroll,
                     literal Tab / 4-col display, focus/caret lifecycle)

crates/android-jni   Mounts identical NotesEngine, wires SyncEvent::RemoteApplied + onPause
                     flush, serializes Brick::Editor Document mode & UTF-16 source spans

android/             Upgrades EditorBrick.kt (borderless Document presentation, Compose
                     VisualTransformation applying CommonMark spans safely across IME,
                     newline Enter key, touch-outside dismiss, Bottom Action Bar Undo/Redo)
```

---

## 3. Data Model, SQLite Schema & Sync Semantics

### 3.1 Tables in Unified `superapp.db` (`app_migrations('notes') = 1`)

#### `notes` (Replicated, Visible to Agents via Guarded `TEMP VIEW`)
```sql
CREATE TABLE notes (
    id          TEXT PRIMARY KEY NOT NULL,         -- RFC 9562 UUIDv7
    title       TEXT NOT NULL DEFAULT 'Untitled',  -- Derived from first non-empty line (<=100 chars, leading '#' stripped)
    body        TEXT NOT NULL DEFAULT '',          -- Plain Markdown source (LF normalized, <= 262144 UTF-8 bytes)
    revision    TEXT NOT NULL DEFAULT '',          -- First 32 hex chars of SHA-256(id || '\0' || body)
    created_ms  INTEGER NOT NULL,                  -- Unix ms
    updated_ms  INTEGER NOT NULL,                  -- Unix ms (updated on content edits; preserved across trash/restore)
    trashed_ms  INTEGER,                           -- NULL = active; Unix ms = in Trash (recoverable)
    deleted_ms  INTEGER                            -- NULL = exists; Unix ms = permanent tombstone (title/body scrubbed)
);

CREATE INDEX idx_notes_active_order
    ON notes(updated_ms DESC, id DESC)
    WHERE trashed_ms IS NULL AND deleted_ms IS NULL;

CREATE INDEX idx_notes_trashed_order
    ON notes(trashed_ms DESC, id DESC)
    WHERE trashed_ms IS NOT NULL AND deleted_ms IS NULL;
```

- **Title derivation (`derive_note_title(body: &str) -> String`)**:
  - Scans `body.lines()`, takes the first line with `!line.trim().is_empty()`, strips leading `#` characters and surrounding whitespace, strips any residual control characters (`\r`, `\t` → space), truncates to 100 Unicode scalar values, and falls back to `"Untitled"` if empty.
- **Line ending normalization**: Editor & agent inputs normalize `\r\n` and `\r` to `\n` before storage and revision hashing.
- **Size cap (`MAX_NOTE_BYTES = 262_144`)**: Enforced on body UTF-8 byte length before every DB write, paste, and agent action; returns a clear non-destructive error rather than silently truncating.
- **Revision hash (`compute_note_revision(id: &str, body: &str) -> String`)**:
  - Lowercase hex prefix (32 chars / 128 bits) of `SHA-256(id || "\0" || body)`.
  - Stored in `notes.revision` atomically alongside `title`, `body`, and `updated_ms` so `sql.query` immediately gives agents the exact revision token without a separate read round-trip.
  - Every `notes.update` re-computes `compute_note_revision(id, current_db_body)` inside the SQLite write transaction and rejects stale revisions cleanly.

#### Local-Only Bookkeeping & FTS5 Tables (`SyncTablePolicy::LocalOnly`, `hidden_from_agent: true`)
```sql
CREATE TABLE notes_local_state (
    note_id   TEXT PRIMARY KEY NOT NULL,
    fts_dirty INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE notes_fts_map (
    rowid_id INTEGER PRIMARY KEY AUTOINCREMENT,
    note_id  TEXT NOT NULL UNIQUE
);

CREATE VIRTUAL TABLE notes_fts USING fts5(
    title,
    body,
    tokenize = 'unicode61 remove_diacritics 2'
);
```
- `notes_fts` indexes **only** non-tombstoned rows (`deleted_ms IS NULL`). Local search queries join `notes_fts_map` → `notes` filtered by active (`trashed_ms IS NULL`) or trash (`trashed_ms IS NOT NULL`).
- On permanent delete (`deleted_ms IS NOT NULL`), the note's `notes_fts` and `notes_fts_map` entries are deleted immediately.
- `notes_local_state`, `notes_fts_map`, `notes_fts`, and all `notes_fts_*` shadow tables are added to `UNCONDITIONALLY_DENIED_TABLES` in `crates/storage/src/query.rs` so tombstoned plaintext can never leak through FTS shadow tables.

### 3.2 Declarative E2EE Sync Policy (`crates/storage/src/sync_meta.rs`)

- Register `"notes"` in `REPLICATED_TABLE_ORDER` (root table, zero foreign keys).
- `TableSchemaDoc.sync`:
  ```rust
  SyncTablePolicy::LwwColumns {
      pk: "id",
      columns: &["title", "body", "revision", "created_ms", "updated_ms", "trashed_ms", "deleted_ms"],
      required_for_insert: &["created_ms"],
      soft_delete_col: Some("deleted_ms"),
  }
  ```
- **Sync Invariants & Merge Rules**:
  1. **Atomic content group**: Every body edit writes `(title, body, revision, updated_ms)` in a single `SyncTx` so all four columns receive the exact same HLC and never tear across concurrent devices.
  2. **Edit vs Trash merge**: Editing `body` never touches `trashed_ms`; trashing sets `trashed_ms = now_ms` without altering `updated_ms` or `body`. If Device A edits while Device B trashes, the note lands in Trash with Device A's latest text (zero data loss); restoring sets `trashed_ms = NULL` with a newer HLC and returns the note to its real `updated_ms` order.
  3. **Permanent Delete Tombstone & Scrub**: Permanent delete writes `deleted_ms = now_ms, trashed_ms = NULL, title = '', body = '', revision = ''` in one `SyncTx`. In `post_apply_lww_projection`, any remote apply that sets `deleted_ms IS NOT NULL` (or lands on a row whose `deleted_ms IS NOT NULL`) immediately scrubs local `title = '', body = '', revision = ''` (without emitting a new sync op) and purges `notes_fts` so tombstoned content never resurrects or lingers on disk.
  4. **CSPRNG `TEMP VIEW` Privacy Guard**: Extend `crates/storage/src/query.rs` to guard `notes` with `SELECT * FROM main.notes WHERE deleted_ms IS NULL` (blocked from direct `main.notes` bypass via SQLite authorizer, identical to `agent_chats`).
  5. **Live Remote Refresh Safety**:
     - `SyncEvent::RemoteApplied` touching `"notes"` triggers `NotesEngine::notify_external_db_change()` → incrementally updates dirty `notes_fts` rows and emits `NotesEvent::Hydrated` to refresh `notes.list` and open `notes.editor` panels.
     - If an open `notes.editor(id)` has **no pending uncommitted local edits**, it smoothly adopts the remote `body` (pushing the prior body onto its local undo stack and clamping caret offsets safely).
     - If an open `notes.editor(id)` **has active uncommitted local typing**, remote hydration does **not** overwrite the live typing buffer; the local debounced write commits with a newer local HLC and wins cleanly.
     - Exception: if the remote update sets `deleted_ms IS NOT NULL` (permanent tombstone), any open editor immediately transitions to read-only `"This note was permanently deleted"` and cancels pending local autosaves so a deleted note is never resurrected.

---

## 4. Panels, Navigation & Actions

All panels strictly obey [DESIGN.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/notes/docs/DESIGN.md): monochrome light palette, zero top bar, zero per-panel titlebars/eyebrows, actions strictly in the single Bottom Action Bar (`Focused › Preview` with `Shift+<key>` for Preview on desktop), global `⌘-`/`⌘+` width and `⇧⌘F` Fullscreen.

### 4.1 `notes.list` (`arg = "active" | "trash"`, default width `4u`)
- **Bricks**: `Header` (`Notes` or `Notes · Trash` + note count stat) + `ListView`.
- **Row Layout**:
  - Primary line: derived single-line `title` (hard newlines/tabs sanitized).
  - Secondary line: compact 1-line body excerpt (first non-empty line after the title line, lightly stripped of leading Markdown prefixes for scannability; empty if single-line note).
  - Right column: relative timestamp (`Just now`, `14m`, `Yesterday`, `Dec 4` — `updated_ms` in Active, `trashed_ms` in Trash).
- **Filtering & `@tag` Grammar**:
  - Free-text query runs through `NotesEngine` FTS5 search (`notes_fts`, prefix-matching the last token so typing filters instantaneously) with substring fallback for punctuation/symbols.
  - `@in:active` (default) / `@in:trash` switches between active notes and Trash in-place (matching `mail.inbox`'s `@in:` convention).
- **Preview & Opening**:
  - Walking rows (`j`/`k`/`↑`/`↓` or click) updates the live Preview child panel (`notes.editor / <id>`) in Source Mode (read-only until focused).
  - Pressing `⏎`, double-clicking a row, clicking inside the Preview editor, or tapping the already-previewed row on Fold 8 promotes focus to `notes.editor` with the caret active and ready to type.
  - Stable cursor retention: background refreshes and autosave reorderings keep the currently selected note highlighted and track its updated position.
- **Actions (Bottom Action Bar)**:
  - **Active view**:
    - `N` — **New Note**: immediately creates a note (UUIDv7), opens & focuses `notes.editor(<id>)` with caret active and ready to type.
    - `#` (or `D`) — **Trash**: moves cursor or marked notes to Trash; directional post-remove advance; closes any open `notes.editor` panels showing trashed notes; raises 10s Bottom Bar Undo alert (`"Moved N note(s) to Trash [Undo]"`).
    - `G` — **Trash**: switches view to Trash (`@in:trash`).
  - **Trash view**:
    - `R` — **Restore**: restores cursor or marked notes back to Active; directional post-remove advance.
    - `#` (`Tone::Alert`) — **Delete Forever**: 2-step inline confirm (`Delete Forever` → `Confirm Delete Forever`), permanently tombstones & scrubs cursor or marked notes.
    - `Empty Trash` (`Tone::Alert`, shown when Trash non-empty): 2-step inline confirm.
    - `G` — **Notes**: switches back to Active notes.

### 4.2 `notes.editor` (`arg = "<note_id>"`, default width `6u`)
- **Two View Modes**:
  1. **Source Mode (default)**:
     - Full-panel `Brick::Editor` (`presentation = Document`, `syntax = MarkdownSource`) — no outer inset card box, no card header bar, comfortable reading measure and padding, quiet subtle status strip at the bottom (`Saved`, `Saving…`, or error in Vermilion; shows byte usage warning only when ≥ 220 KiB of the 256 KiB cap).
     - Focusing the panel immediately restores text input focus at the saved caret/selection without requiring an extra click.
     - Caret is hidden whenever the panel, window, or an overlay (`⌘K`, Help, `⌃Tab`) owns keyboard focus.
  2. **Read / Rendered Mode (`V` toggle)**:
     - `Header` (derived title + last edited timestamp) + `Brick::RichDocument(parse_markdown_to_rich_doc(&body))`.
     - Selectable text by default (`SelectableText` on macOS, `SelectionContainer` on Fold 8); clicking/tapping `http://`, `https://`, `mailto:`, or `superapp://panel/...` opens the destination natively.
- **Trashed / Permanently Deleted States**:
  - If the note is in **Trash** (e.g. opened from `@in:trash` or trashed remotely while open): editor renders read-only with a compact monochrome callout `"This note is in Trash — restore to edit"` and offers `Restore` (`R`) and `Delete Forever` (`#`).
  - If the note was **Permanently Deleted** remotely or by an agent: editor locks read-only with a callout `"This note was permanently deleted"` and cancels any queued autosave.
- **Actions (Bottom Action Bar; Preview uses `Shift+<key>` on desktop)**:
  - `V` / `⇧V` — **Read** (in Source Mode) / **Edit** (in Read Mode).
  - `N` — **New Note** (creates a fresh note and opens/focuses it cleanly).
  - `⌘Z` / `⇧⌘Z` — **Undo / Redo** (surfaced as tap chips in Fold 8's Bottom Action Bar while in Source Mode; desktop uses standard `⌘Z` / `⇧⌘Z`).
  - `⇧⌘C` — **Copy Markdown** (copies raw note body via `Effect::CopyToClipboard`).
  - `#` / `⇧#` (`Tone::Alert`) — **Trash** (trashes active note, advances parent `notes.list` directionally, closes editor if no next note, pushes 10s Undo alert).
  - *(In Trash state: `R` Restore, `#` Delete Forever.)*
- **Keyboard Escape Discipline (Desktop)**:
  - Inside `notes.editor` Source Mode: if there is an active text selection, `Esc` collapses the selection; otherwise if Fullscreen is active, `Esc` exits Fullscreen (preserving [DESIGN.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/notes/docs/DESIGN.md) Fullscreen law); otherwise `Esc` leaves typing mode so panel-level shortcuts (`V`, `#`, `N`, `⌘[` etc.) work with single keystrokes (pressing `⏎`, `I`, or clicking text re-enters typing mode immediately).
  - While actively typing in Source Mode: standard Cocoa/Emacs editing keys + printable letters go strictly to the editor; shell `Cmd` chords (`⌘W`, `⌘K`, `⌘I`, `⇧⌘A`, `⇧⌘F`, `⌘-`, `⌘+`, `⌘[`, `⌘]`, `⌘Z`, `⇧⌘Z`, `⌘O`, `⌃Tab`), `⇧⌘C` (Copy Markdown), and **`⌘E`** (Toggle Edit/Read, unclaimed globally) work directly without leaving insert mode. `V` also toggles Edit/Read when not actively typing (and `⇧V` works on Preview).

### 4.3 Launcher (`⌘K`) & Panel Links
- **Static Launcher entries**:
  - `Notes` (`notes.list / active`)
  - `New Note` (`notes.new` — creates a note and focuses `notes.editor(<id>)`)
  - `Notes · Trash` (`notes.list / trash`)
- **Dynamic Launcher search**: active notes stream into `launch_catalog_for_search` (capped default preview, full search on query) so typing any note title/snippet in `⌘K` jumps straight to or opens `notes.editor(<id>)`.
- **Internal Panel Links**: `parse_superapp_panel_link` supports `superapp://panel/notes.list`, `superapp://panel/notes.list/trash`, and `superapp://panel/notes.editor/<uuid>`.

---

## 5. Reusable Markdown Source Editor (`Brick::Editor` Upgrade)

Rather than inventing a Notes-only widget, we cleanly extend the existing semantic `Brick::Editor` so Notes, Mail Drafts, and future Files editing share one battle-tested editor foundation across macOS GPUI and Android Fold 8.

### 5.1 `Brick::Editor` Schema Extension (`crates/core/src/ui.rs`)
```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditorPresentation {
    /// Framed inset card with header label (used by Mail Draft compose).
    #[default]
    Card,
    /// Full-panel distraction-free writing surface (used by Notes and future Files).
    Document,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditorSyntax {
    #[default]
    Plain,
    MarkdownSource,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourceStyle {
    pub bold: bool,
    pub italic: bool,
    pub dim: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceStyleSpan {
    pub start: usize, // UTF-8 byte offset (JNI also projects UTF-16 code-unit offsets for Compose)
    pub end: usize,
    pub style: SourceStyle,
}
```
`Brick::Editor` gains backwards-compatible defaulted fields:
- `presentation: EditorPresentation`
- `syntax: EditorSyntax`
- `style_spans: Vec<SourceStyleSpan>` (cached; recomputed off-thread for large docs)
- `read_only: bool`
- `error: Option<String>`

### 5.2 CommonMark Source Spans (CodeMirror Mode)
Shared pure-Rust parser (`pulldown-cmark` `default-features = false`, `Options::ENABLE_STRIKETHROUGH`) using `.into_offset_iter()`:
- `Tag::Heading { .. }` | `Tag::Strong` → `bold: true` (headings stay at normal body font size).
- `Tag::Emphasis` → `italic: true`.
- `Tag::CodeBlock(_)` | `Event::Code(_)` | `Tag::BlockQuote(_)` | `Tag::Strikethrough` | `Tag::Link { .. }` → `dim: true` (`InkSecondary` `#6B6B6B`).
- Overlapping ranges flatten cleanly into non-overlapping sorted spans (`bold + italic + dim` compose cleanly) verified on UTF-8 char boundaries.
- **Performance**:
  - Notes ≤ `32 KiB` parse synchronously in `< 0.2ms` (instant zero-latency highlight as you type).
  - Notes `> 32 KiB` parse asynchronously on a background worker with coalescing; while in flight, the UI clamps prior spans safely to text bounds — guaranteeing **0 dropped frames @ 120Hz**.

### 5.3 Desktop GPUI (`crates/desktop/src/text_input.rs`) & Android Compose (`EditorBrick.kt`) Upgrades
1. **Merged Highlights**:
   - **macOS GPUI**: `EditableText` accepts `style_spans` and merges them with the active text-selection background highlight into sorted non-overlapping `gpui::HighlightStyle` runs passed to `StyledText` — font weight, italic style, muted ink color, and selection background compose cleanly with identical line metrics.
   - **Android Fold 8**: `EditorBrick.kt` uses a `VisualTransformation` mapping precomputed UTF-16 `SourceStyleSpan` ranges into `AnnotatedString` `SpanStyle`s (`FontWeight.Bold`, `FontStyle.Italic`, `SuperappColors.InkSecondary`) without mutating `TextFieldValue` or disrupting Samsung Keyboard / Gboard IME composition.
2. **Tab Handling**:
   - In `Document` presentation, `Tab` inserts literal `\t` (rendered at 4-column visual stops, matching v1); `Card` / Mail single-level behavior remains untouched.
3. **Caret-Following Auto-Scroll**:
   - Both GPUI `PanelView` scroll container and Android Compose `BringIntoViewRequester` / `BasicTextField` scroll the viewport smoothly whenever the caret moves out of the visible band (typing, Enter, arrows, `⌘↑`/`⌘↓`, paste, undo/redo) on long multi-hundred-line notes.
4. **Burst-Coalesced Local Undo/Redo (`DocumentUndoStack`)**:
   - Replaces the 1-char-per-snapshot 64-entry limit for `Document` editors:
     - Coalesces rapid contiguous typing runs (< `750ms` between edits, breaking cleanly on word/newline transitions, deletion runs, paste/cut, or external agent/sync updates).
     - Keeps up to **200** checkpoints within an **8 MiB** per-editor memory cap.
     - Stores `(text, cursor_anchor, cursor_head)` so `⌘Z` / `⇧⌘Z` restores the exact caret/selection.
5. **Focus & Touch Lifecycle**:
   - Desktop: focusing `notes.editor` immediately puts the caret live; inactive panels/windows/overlays hide the caret.
   - Fold 8: multiline `BasicTextField` preserves the Android keyboard newline (`Enter`) key (`ImeAction.Default`), never steals focus while scrolling Overview/Preview, and dismisses the keyboard cleanly on tap outside text or Predictive Back.

### 5.4 Autosave Coalescing & Shutdown Durability (`crates/notes/src/engine.rs`)
- Each edit updates `ShellState` optimistically (`revision` / `title` / `list` row reorder deferred gently until cursor moves or debounced commit, keeping typing at 120 FPS) and enqueues `Effect::NotesSaveBody { note_id, body, seq }`.
- `NotesEngine` maintains a per-note coalescing slot:
  - Resets a `250ms` idle debounce timer per edit, capped at `1.5s` from the first dirty edit in a continuous typing burst.
  - Commits `(title, body, revision, updated_ms)` inside one `SyncTx` + updates `notes_fts`.
  - Emits `NotesEvent::Saved { note_id, seq, revision, updated_ms }` (or `NotesEvent::SaveFailed { note_id, seq, error }`).
- **Flush Barriers**:
  - Closing `notes.editor`, switching to Read mode, copying Panel Context (`⌘I` / `⇧⌘A`), Android `onPause`, and macOS `Cmd+Q` / window close trigger an explicit `NotesEngine::flush_note(id)` or `NotesEngine::flush_all()` that drains every pending debounced write to SQLite WAL + `sync_outbox` before teardown.

---

## 6. Agent Actions, Panel Context & Custom Panels

### 6.1 Declarative `NOTES_APP` (`crates/core/src/registry.rs`)
- Registers `notes` table (with full column docs, read notes, write policy, and `LwwColumns` sync policy) + internal hidden FTS/state tables (`notes_fts`, `notes_fts_map`, `notes_local_state`).
- System prompt guidance: agents discover and read active notes with `sql.query` (`SELECT id, title, body, revision, updated_ms FROM notes WHERE trashed_ms IS NULL ORDER BY updated_ms DESC LIMIT 20`), use `notes.read` if a long note is truncated by `sql.query`'s 64 KiB cap, and link to notes with `[Title](superapp://panel/notes.editor/<id>)`.

### 6.2 Agent Actions (`AppActionSpec`)

| Action | Gate | Lane | Input | Behavior & Result |
|---|---|---|---|---|
| `notes.create` | `AutoRun` | `BackgroundWorker` | `{ body }` | Validates `<= 256 KiB`, normalizes LF, inserts via `SyncTx`, updates FTS. Returns `{ id, title, revision, updated_ms, panel_link }`. |
| `notes.read` | `AutoRun` | `BackgroundWorker` | `{ id, offset? }` | Paginated UTF-8 reader (64 KiB/page) for long active or trashed notes (`deleted_ms IS NULL`). Returns `{ id, title, body, offset, total_bytes, next_offset, revision, trashed_ms, updated_ms, panel_link }`. |
| `notes.update` | `AutoRun` | `BackgroundWorker` | `{ id, body, revision }` | Validates `<= 256 KiB` & live `revision` CAS inside SQLite write tx (refuses missing, trashed, deleted, or stale revision). Updates `(title, body, revision, updated_ms)` via `SyncTx`, refreshes open editors live (preserving local undo!), returns `{ id, title, revision, updated_ms, panel_link }`. |
| `notes.trash` | `AutoRun` | `BackgroundWorker` | `{ id }` | Sets `trashed_ms = now_ms` on an active note via `SyncTx` (reversible). Returns `{ id, trashed_ms }`. |
| `notes.restore` | `AutoRun` | `BackgroundWorker` | `{ id }` | Clears `trashed_ms = NULL` on a trashed non-deleted note via `SyncTx`. Returns `{ id, title, panel_link }`. |
| `notes.permanent_delete` | `AskApproval` | `BackgroundWorker` | `{ id }` | Pauses on inline Allow/Refuse card showing note title & excerpt. On Allow: scrubs `title`/`body`/`revision`, sets `deleted_ms = now_ms`, purges FTS via `SyncTx`. |

- **FIFO Write Fence (`NotesEngine::after_local_writes()`)**: Before executing any Agent or Custom Panel `sql.query`, or resolving a `notes.*` tool result, the host awaits `NotesEngine::after_local_writes()` (mirroring `MailEngine::after_local_writes()`) so immediate reads always reflect just-committed writes.

### 6.3 Panel Context (`⌘I` / `⇧⌘A`)
- `notes.list`: exposes scope (`active` / `trash`), active filter query, highlighted note ID, and backing SQL query (`SELECT id, title, substr(body, 1, 200) AS snippet, updated_ms FROM notes WHERE trashed_ms IS NULL AND deleted_ms IS NULL ORDER BY updated_ms DESC LIMIT 50`).
- `notes.editor`: flushes any pending edit, then exposes `id`, `title`, `revision`, `updated_ms`, `trashed_ms`, mode (`source`/`read`), and the backing SQL query (`SELECT id, title, body, revision, created_ms, updated_ms, trashed_ms FROM notes WHERE id = '<id>' AND deleted_ms IS NULL`) — bounded per `AGENTS_SPEC.md` (up to 16 KiB body / 32 KiB pill cap).

---

## 7. Implementation Milestones & Verification Plan

| Milestone | Scope | Verification Gate |
|---|---|---|
| **M1 — Storage, Sync & Engine** | `crates/notes` (`db.rs`, `engine.rs`), `crates/storage` (`REPLICATED_TABLE_ORDER`, `post_apply_lww_projection`, CSPRNG `TEMP VIEW` guard + FTS deny), `NOTES_APP` in `registry.rs`. | `verify_schema_parity` + `verify_sync_schema_parity`, multi-device `LwwColumns` convergence tests (edit/trash/restore/tombstone scrub), coalesced save + flush + FIFO fence tests, `sql.query` tombstone-privacy attack tests. |
| **M2 — Core Panels & Markdown Spans** | `crates/core` (`notes_model.rs`, `apps/notes.rs`, `state/notes_ops.rs`), `pulldown-cmark` source spans, `DocumentUndoStack`, `Brick::Editor` extensions, `GlobalAlertAction::RestoreTrashedNotes`, Launcher & `superapp://panel/` links, Agent action wiring. | Headless E2E suite covering create/edit/autosave/title-derivation/FTS/Trash+Undo/Restore/Permanent-Delete/Read-toggle/Agent-CAS-update/Panel-Context, `cargo test --workspace`. |
| **M3 — macOS GPUI Desktop** | `crates/desktop` (`shell/notes_host.rs`, `SyncEvent::RemoteApplied`, `Cmd+Q` flush, `EditableText` Document mode + merged style/selection highlights + caret auto-scroll + literal Tab). | Desktop GPUI E2E suite (typing, CommonMark highlights, undo/redo + caret restore, long-note auto-scroll, `V`/`⌘E` Read toggle, Trash + Undo alert, Agent live refresh), `cargo clippy --workspace --all-targets -- -D warnings`, `--bench-overview >= 60 FPS`. |
| **M4 — Android Galaxy Fold 8** | `crates/android-jni` (`NotesEngine` mount, `onPause` flush, UTF-16 span projection), `android/` (`EditorBrick.kt` Document mode + `VisualTransformation` + IME/newline/touch-outside + Bottom Bar Undo/Redo chips, `SnapshotCodec.kt`, golden snapshots). | Cross-compile `aarch64-linux-android --offline`, `:app:testDebugUnitTest :app:assembleDebug --offline --no-daemon` (0 warnings), cold-launch & Cover/Inner/Overview verification on `SM_F971B` (`R3GL70B5D3N`). |
| **M5 — Cross-Model Review & Hardening** | Independent Claude + Codex review rounds (zero open P0/P1), full `scripts/verify.sh --full`, live macOS ↔ Fold 8 E2EE sync verification. | Full verification suite pass, zero warnings, ready for PR. |
