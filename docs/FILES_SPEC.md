# Superapp v2 — Files Browser & Universal File Viewer Specification

> **Status**: Implemented across `crates/files`, `crates/core`, `crates/agents`, `crates/desktop` (macOS GPUI Metal), and `crates/android-jni` + `android/` (Galaxy Fold 8 Jetpack Compose).
> **Companion docs**: [DESIGN.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/files/docs/DESIGN.md) (monochrome light, Preview, Sidebar, Overview, 60/120 FPS, Fold 8 parity), [MAIL_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/files/docs/MAIL_SPEC.md), [AGENTS_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/files/docs/AGENTS_SPEC.md), [SYNC_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/files/docs/SYNC_SPEC.md), [TESTING.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/files/docs/TESTING.md).
> **v1 reference**: `main:docs/book/src/files.md`, `viewers.md`, `media.md`, `cr-019-walk-pick-return.md`, `app/src/apps/files/*`, `app/src/platform/disk.rs`, `app/src/platform/watch/*`.

---

## 1. Product Vision & Confirmed Decisions

The Files app brings fast, keyboard-first desktop and touch-parity Galaxy Fold 8 disk browsing, safe non-overwriting file operations, a universal native File Viewer (Text/Code/Markdown, Images, PDF, Video, Audio, Archives), in-app File Picking, OS Drag-and-Drop, and Agent filesystem tools directly into Superapp v2 — carrying forward v1's core safety and simplicity guarantees while natively fitting v2's GPUI Metal + Jetpack Compose architecture, Universal UI bricks, Actionable Global Alerts, and 120 FPS Overview zoom.

### Confirmed Decisions
1. **Stateless / Disk Is the State**:
   - Files stores **zero synced SQLite tables** (device-local filesystem only, completely excluded from `SYNC_SPEC.md` replication).
   - Two panel kinds:
     - **`files.dir`** (`5u` default): lists one directory as a `ListView` with breadcrumbs, inline `Go to` path completion, sort & hidden toggles, multi-select marks, live FS watching, and optional **Pick Mode**.
     - **`files.card`** (`6u` default): shows one file's metadata and universal native **File Viewer** (used for browsed files, Picker Mode previews, and **Mail attachments**).
   - One Launcher root: **Files** (`files.dir` at `~`). Display paths normalize home-relative paths as `~/…` and absolute paths as `/…`, resolving `~` to `$HOME` on macOS and `/storage/emulated/0` on Galaxy Fold 8.
2. **Full Universal File Viewer (Shared With Mail Attachments)**:
   - **Text & Code**: Up to 64 KiB UTF-8 preview (lossy fallback), selectable by default; monospace rendering for source/config/log/structured files.
   - **Markdown (`.md`, `.markdown`)**: Rendered natively via v2's `RichDocument` brick with a **`Raw` (`V`)** toggle to inspect raw source.
   - **Images**: PNG, JPEG, WebP, GIF (≤ 20 MiB, sniffed by magic bytes so misnamed files still render), fit-image / fit-width / zoom / trackpad & touch pinch-zoom + pan.
   - **PDF**: Shared pure-Rust **`hayro`** engine (≤ 64 MiB), continuous vertical scroll with mixed page sizes & rotation, fit-page / fit-width / zoom / pan, cross-page Unicode text selection & copy (with background extraction for off-cache pages), and clickable HTTP/HTTPS/mailto/internal page & named-destination links.
   - **Video & Audio**: Inline native playback with play/pause (`Y`), scrubbable hairline progress + time (`0:17 / 0:42`), strict **one-at-a-time** playback across all panels, automatic pause on close / Locus switch / scroll off-screen, and **120 FPS Overview zoom compatibility** (zero floating native overlay views!). Includes Ogg/Opus playback on macOS (Android `MediaPlayer` decodes Opus natively).
   - **Archive Peek**: Read-only bounded listing (first 200 entries with sizes) for `.zip`, `.tar`, `.tar.gz`/`.tgz` without extracting anything.
   - **Mail Attachment Viewing**: Clicking/tapping any attachment chip in `mail.thread` (or `mail.draft`) downloads on demand and opens it in a joined child `files.card` panel (attachment mode: full shared viewer + `Open` in OS + `Copy` to Files clipboard + `Copy path`, with destructive rename/delete suppressed).
3. **In-App File Picker + Files Clipboard + External Drag-and-Drop**:
   - **In-app Files Picker Mode**: Any caller panel (first: `mail.draft`, extensible via a generic `PickerTarget` contract) can open `files.dir` joined as a child panel in **Pick Mode**. Write verbs disappear; walking subdirectories and previewing `files.card` stays in Pick Mode; confirming chooses marked rows (or cursor row / card file), delivers paths to the caller, and closes the outermost picker.
   - **Files Internal Clipboard**: `Copy` (`P`) / `Move` (`M`) holds path(s) in-memory; `mail.draft` offers `Attach from Files` whenever the clipboard holds valid files, and any `files.dir` offers `Copy here` / `Move here` (`V`).
   - **External OS Drag-and-Drop**:
     - **macOS GPUI**: `on_drop::<gpui::ExternalPaths>` onto `mail.draft` attaches dropped files directly; dropping onto `files.dir` queues a safe background `copy` run into that directory.
     - **Android Fold 8 Compose**: `Modifier.dragAndDropTarget` (multi-window / split-screen drag) onto `mail.draft` attaches dropped URIs; dropping onto `files.dir` copies dropped URIs into that directory.
   - **OS Picker Fallback**: Retain a secondary `System Picker` action on `mail.draft` (for macOS Finder / Android SAF cloud providers like Google Drive & Photos) alongside the primary in-app Files Picker.
4. **Files-Scoped Safe Undo (`⌘Z` / `⇧⌘Z`)**:
   - Strictly scoped to the Files app (active when a `files.*` panel is focused — consistent with `DESIGN.md`'s no-cross-app-undo rule).
   - Every reversal checks **`(dev, ino)` object identity** (never trusting paths alone) and expires stale/modified entries rather than overwriting or removing the wrong file:
     - **Rename**: moves back if `(dev, ino)` matches and original name is free (supports APFS case-only renames).
     - **Move**: moves back if `(dev, ino)` matches and original path is free.
     - **New dir**: removes directory ONLY if `(dev, ino)` matches AND directory is empty.
     - **Delete**: undoable **only when OS Trash is available** (macOS `NSFileManager::trashItemAtURL:`) and the trashed object is still in Trash with matching `(dev, ino)`. On Android, permanent delete is **confirmation-gated** and **never recorded on the undo stack**.
     - **Copy**: on macOS, undo moves created copies to OS Trash if `(dev, ino)` matches; on Android (no OS Trash), copies are not pushed onto the undo stack so undo never silently permanently deletes user files.
     - **Isolated staging requirement**: atomic `(dev, ino)`-verified Undo claims require an isolated same-volume staging directory (supported automatically on macOS APFS/HFS+, Linux ext4/btrfs/tmpfs/udisks, and Android app-isolated volumes; automatically disabled upfront on macOS FAT32/exFAT drives and Android bind-mounted shared FUSE volumes without per-app same-device isolation so Undo never fails after the fact).
5. **Android Galaxy Fold 8 First-Class Support**:
   - **`MANAGE_EXTERNAL_STORAGE`** (`All files access`) declared in `AndroidManifest.xml`, checked via `Environment.isExternalStorageManager()`, with an in-panel **Grant All Files Access** button opening `ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION` for `dev.superapp.v2` and auto-refreshing on `onResume()`.
   - **`~`** maps to `/storage/emulated/0` (Internal Storage root).
   - **`Open`**: Wired via `FileProvider` (`dev.superapp.v2.fileprovider` with `<external-path name="external_files" path="." />`) + `ACTION_VIEW` + `FLAG_GRANT_READ_URI_PERMISSION`.
   - **Delete on Android**: **Confirmation-gated permanent delete** (explicit inline confirmation banner + Vermilion `Confirm Delete` action showing item name/count; never silent, never undoable).
   - **FS Watcher**: Per-directory non-recursive `inotify` watcher.
6. **Agent Tools & Approval Gates (`AppRegistry` / `FILES_APP`)**:
   - All **8 v1 tools** ported declaratively to `AppRegistry` (available to Agents via progressive `tool_search` and to Custom Panels via `actions.call`):
     - **Reads (`ActionGate::AutoRun`)**: `files.list`, `files.read` (64 KiB paginated text + native Anthropic `image` & `document` PDF blocks reusing `crates/agents/src/attachments.rs` + `hayro` paginated text fallback for 15–64 MiB PDFs).
     - **Writes (`ActionGate::AskApproval`, origin-device only per `SYNC_SPEC.md`)**: `files.mkdir`, `files.rename`, `files.move`, `files.copy`, `files.trash`, `files.write` (UTF-8 ≤ 1 MiB, atomic staged replace).
   - Full **Panel Context (`⌘I` / `⇧⌘A`)** on both `files.dir` and `files.card`.
7. **High-Leverage Ergonomics Beyond v1**:
   - **Sort toggle (`S`)**: Cycles `Name ↑` → `Modified ↓` → `Size ↓` → `Name ↓` (directories always first).
   - **Quick hidden-files toggle (`⌘.` / `.`)**: Instant dotfile toggle without typing `@hidden` (interoperates with `@hidden` filter).
   - **Symlink visibility**: `↗` indicator on rows, `→ target` line in `files.card` Meta, Vermilion warning for dangling symlinks.
   - **Markdown rendered view** with `Raw` (`R`) toggle + **Archive peek** for `.zip`/`.tar`/`.tar.gz`.
   - **External Drag-and-Drop** onto `mail.draft` and `files.dir`.

### Explicitly Out of Scope (v1 of Files)
- Inline text file editing inside `files.card` (read-only preview; use OS `Open` until a dedicated Notes/Editor app lands).
- Recursive global disk search / Spotlight indexing (`files.dir` filters one directory at a time).
- Cloud drives / SFTP / SMB virtual filesystems (only local OS paths visible on disk).
- PDF password entry, PDF annotations/editing, or OCR on image-only scans.
- Video/audio volume slider, playback speed, subtitles, or picture-in-picture.
- Cross-device syncing of local files or open local paths.

---

## 2. Workspace & Crate Architecture

`superapp-core` remains **100% pure, deterministic, zero-I/O Rust** (only optional `serde`). All filesystem I/O, atomic operations, background runner, watcher, preview decoding, `hayro` PDF rendering, and macOS Opus decoding live in a new shared workspace crate **`crates/files`**, mounted identically by `crates/desktop` and `crates/android-jni`:

```text
crates/core          Pure ShellState, files_model.rs, apps/files.rs, state/files_ops.rs,
                     FILES_APP AppDescriptor, extended ListView numeric/date filter ops,
                     Brick::PathBar & Brick::FileViewer, Effect::Files* variants, headless tests
crates/files         NEW shared crate (macOS + aarch64-linux-android):
                     - disk.rs        Disk trait + RealDisk (macOS/Android) + MemDisk/TempDisk
                     - path.rs        ~/ & / normalization, Emacs root restart, FileKind, mime_of
                     - ops.rs         Safe no-overwrite copy_tree, move_path (RENAME_EXCL /
                                      renameat2 RENAME_NOREPLACE, APFS case-only, EXDEV),
                                      make_dir, macOS Trash, Android permanent_delete,
                                      staged atomic write, (dev, ino) FileId
                     - runner.rs      FilesEngine sequential write queue, progress, cancel,
                                      (dev, ino)-verified Files undo/redo stack
                     - watcher.rs     Per-dir non-recursive FSEvents (macOS) / inotify (Android)
                     - preview.rs     Bounded text/image/PDF/archive metadata & content loader
                     - pdf.rs         Pure-Rust hayro PDF parser, rasterizer (96 MiB LRU),
                                      text extractor (8 MiB / 64-page LRU), cross-page copy, links
                     - opus.rs        #[cfg(target_os = "macos")] Ogg Opus software decoder
                     - agent_tools.rs All 8 files.* agent tool executors
                     - demo.rs        Deterministic writable in-memory fixture tree for tests
crates/agents        Wires files.* deferred tools (AutoRun reads, AskApproval writes,
                     origin-device enforcement) + native image/PDF media blocks
crates/desktop       macOS GPUI 0.2.2 + Metal:
                     - shell/files_host.rs  Hosts FilesEngine, drains Effect::Files*,
                                            handles ExternalPaths drag-and-drop
                     - render_files.rs      GPUI Metal renderers for PathBar & FileViewer
                                            (Image, PDF canvas+selection+links, AVPlayer
                                            CVPixelBuffer->RenderImage video, Opus CoreAudio)
                     - macos.rs             NSFileManager::trashItemAtURL:, AVPlayer bridge,
                                            CoreAudio output, safe OS open
crates/android-jni   Fold 8 JNI bridge:
                     - Hosts identical FilesEngine, Effect::Files* & FilesEvent pump
                     - Direct binary JNI bitmap channel for PDF page rasters (never Base64 in JSON!)
android/             Fold 8 Jetpack Compose:
                     - FilesBricks.kt       PathBar + FileViewer (Image pinch-zoom, PDF canvas +
                                            long-press selection + links, MediaPlayer +
                                            AndroidEmbeddedExternalSurface video + audio strip)
                     - FilesPlatformBridge.kt MANAGE_EXTERNAL_STORAGE, FileProvider external-path
                                              ACTION_VIEW, Compose dragAndDropTarget
```

### Offline Android NDK Build Guarantee
- `hayro` (PDF), `image` / `imagesize` (already in `Cargo.lock`), `flate2` / `async_zip` / `tar` (archives), and Linux `inotify` syscalls are **100% pure Rust with zero C libraries** on Android.
- `ogg` / `opus` (if needed for macOS voice notes / `.opus`) are strictly gated behind `#[cfg(target_os = "macos")]`, since Android `MediaPlayer` natively decodes Ogg/Opus.
- After a single `cargo fetch`, `aarch64-linux-android` cross-compilation stays 100% `--offline` with zero NDK C-toolchain surprises.

---

## 3. Universal Semantic UI Brick Extensions

Following [DESIGN.md §3](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/files/docs/DESIGN.md#L92-L118), Files reuses existing bricks (`Header`, `ListView`, `Meta`, `Text`, `RichDocument`) and introduces **only two general-purpose, cross-app reusable bricks**:

### 1. `Brick::PathBar(PathBarModel)` *(reusable for Files, future Vault/KB/Git tree browsers)*
- **Default state (Breadcrumbs)**: Shows the last 4 path ancestors (`~ / Downloads / 2026`) as monochrome clickable links that navigate the panel in place, plus an optional compact right-aligned status badge (e.g., sort mode `Name ↑` / `Hidden` indicator).
- **Inline `Go to` mode (`G` / `⌘G`)**: Replaces the breadcrumb line with a single-line path input seeded with the current directory, live segment completion dropdown (`Tab` accepts, `↑/↓` cycles, `⏎` navigates, `Esc` restores breadcrumbs), Emacs root-restart rules (`~/Downloads//tmp` → `/tmp`, `~/a/~/b` → `~/b`), and non-blocking inline refusal text for relative or missing paths.
- **Inline prompt mode (`New dir` `N` / `Rename` `R`)**: Opens a compact inline single-line text input (Rename pre-fills and selects the existing name, auto-focusing the panel when triggered from a parent list's preview chord), `⏎` submits, `Esc` cancels.
- **Inline confirmation / refusal / permission banner**:
  - Refusal line (e.g., `"a name is not a path"`, `"notes.txt already exists"`) shown directly under the bar in subtle Vermilion (`Tone::Alert`).
  - Android permanent-delete confirmation banner (`"Permanently delete 3 items? Cannot be undone."` with explicit Vermilion `Confirm Delete` and monochrome `Cancel`).
  - Android missing-permission banner (`"All files access required to browse device storage."` with `Grant Access` button).

### 2. `Brick::FileViewer(FileViewerModel)` *(reusable for `files.card`, Mail attachments, future Notes/Telegram/KB)*
A single native GPU-rendered viewer brick with five semantic content variants (zero WebView, zero floating native views):

```rust
pub enum FileViewerContent {
    Loading { label: String },
    Error { message: String },
    Empty { message: String }, // e.g. "Not there any more" or binary summary
    Text {
        content: String,
        monospace: bool,
        truncated_at: Option<u64>, // e.g. "Showing first 64 KB of 4.2 MB"
        total_bytes: u64,
    },
    Image {
        local_path: String,
        pixel_width: u32,
        pixel_height: u32,
        fit_mode: ViewerFitMode, // FitPage | FitWidth | CustomZoom(u16 /* percent */)
    },
    Pdf {
        doc_id: u64,              // handle into FilesEngine PDF cache
        local_path: String,
        page_count: usize,
        pages: Vec<PdfPageDim>,   // width_pt, height_pt, rotation per page
        fit_mode: ViewerFitMode,
        current_page: usize,
        copy_progress: Option<String>, // e.g. "Copying pages 4/18…"
    },
    Media {
        media_id: u64,            // handle into playback coordinator
        local_path: String,
        kind: MediaKind,          // Video | Audio
        aspect_ratio: Option<(u32, u32)>, // default 16:9 until video reports dimensions
        playing: bool,
        position_ms: u64,
        duration_ms: Option<u64>,
        error: Option<String>,
    },
    Archive {
        format_label: String,     // "ZIP archive", "Gzipped tar archive"
        total_entries: usize,
        truncated: bool,
        entries: Vec<ArchiveEntryRow>, // path, is_dir, uncompressed_bytes
    },
}
```

- **Markdown files (`.md` / `.markdown`)**: `files.card` renders `Brick::RichDocument` by default (reusing v2's `markdown.rs` parser) and switches to `Brick::FileViewer(Text { monospace: true })` when the user toggles `Raw` (`R`).
- **Overview 120 FPS Invariant**:
  - **macOS GPUI**: Images, PDF pages, and Video frames all paint as `Arc<RenderImage>` inside GPUI's Metal scene, scaling automatically through `ScaledSubtree` + 4-tap RGSS at 120 FPS.
  - **Android Compose**: Images & PDF pages paint as `ImageBitmap` on Compose `Canvas`; Video renders via `AndroidEmbeddedExternalSurface` (`TextureView`-backed `RenderNode`) so `placeWithLayer` GPU zoom & `RoundedCornerShape` clip work seamlessly at 120 FPS.

---

## 4. `ListView` Query Grammar Extension

To support v1's full Files filtering natively (and upgrade SQL/Mail/Custom Panels simultaneously), [crates/core/src/listview/query.rs](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/files/crates/core/src/listview/query.rs) gains two typed `TagKind` variants alongside existing `Bool` and `Valued`:

- **`TagKind::Numeric`**: Supports `=`, `>`, `>=`, `<`, `<=` (and `:`, treated as `=`) with human byte suffixes (`b`, `kb`/`k`, `mb`/`m`, `gb`/`g`, case-insensitive, binary 1024-base). Examples: `@size>10mb`, `@size<=500kb`, `@size=0`.
- **`TagKind::Date`**: Supports `=`, `>`, `>=`, `<`, `<=` (and `:`, treated as `=`) accepting both `dd.mm.yyyy` (v1 format) and ISO `yyyy-mm-dd`. Examples: `@modified>=01.12.2026`, `@modified>2026-11-01`.
- **Switch-style `@hidden`**: Naming `@hidden` (or `@not:hidden`, preserving v1 behavior) enables dotfiles in the listing; by default dotfiles are hidden unless `@hidden` is present in the filter OR the panel's quick `Hidden` toggle (`⌘.` / `.`) is active.

### `files.dir` Filter Tags
| Tag | Type | Semantics |
|---|---|---|
| `@dir` | Bool | Directories only (`@not:dir` = files only) |
| `@hidden` | Bool (switch) | Include dot-files in listing |
| `@kind:` | Valued | `image`, `text`, `pdf`, `video`, `audio`, `archive`, `other` |
| `@size` | Numeric | File size in bytes (`=`, `>`, `>=`, `<`, `<=`, with `b/kb/mb/gb`); dirs never match size predicates |
| `@modified` | Date | Last modified date (`dd.mm.yyyy` or `yyyy-mm-dd`, with `=`, `>`, `>=`, `<`, `<=`) |

Plain text terms use `ListView`'s existing relevance ranking (exact filename → prefix → word boundary → substring), while preserving directories-first + active sort order when no plain-text query is active (`server_ordered = true` when query has no text terms).

---

## 5. Panels, Navigation, Actions & Shortcuts

### A. Directory Panel (`files.dir`)
- **Identity**: `PanelKey::new("files.dir", "<display_path>")` (or `PanelKey::new("files.dir.pick", "<display_path>")` / pick state carried on `PanelState::FilesDir { pick: Option<PickerSession>, .. }` so pickers never collide with normal directory panels in Launcher/MRU!).
  - Wait — keeping distinct `kind: "files.dir"` for browsing and carrying `pick: Option<PickerSession>` inside `PanelState::FilesDir` (with `PanelKey` arg encoding `path` or `path?pick=<asker_id>`) guarantees a picker never steals focus from an already-open normal `files.dir` of `~/Downloads`!
- **Columns / Row Layout**:
  - Tabular `ListView` rows: `NAME` (trailing `/` for dirs, subtle `↗` suffix for symlinks), `SIZE` (`—` for dirs, human-formatted `640 B`, `84 KB`, `1.2 MB`, `2.4 GB` for files), `MODIFIED` (`dd.mm.yyyy` or relative recent time).
  - Empty directory: *"Nothing here"*. Emptied by filter: *"Nothing under this filter"*. Directory vanished/unreadable: clear inline status banner.
- **Preview & Focus Rules**:
  - Moving cursor (`↑/↓`, `j/k`, single click/tap) previews a subdirectory as a child `files.dir` or a file as a child `files.card` without moving focus (respecting v2's `Focused | Preview` visibility & stability invariants).
  - `⏎` / double-click / tapping the already-previewed row promotes focus into the child panel.
  - Clicking a breadcrumb replaces the current `files.dir` in place (and clears/updates its preview cleanly).
  - Directional post-delete advance: deleting the previewed item or marked rows advances cursor + Preview in `ListState::last_move_dir`.
- **Actions (Bottom Action Bar — Normal Mode)**:
  - Always available:
    - `New dir` (`N`) — opens inline name prompt
    - `Go to` (`G` / `⌘G`) — opens inline path field with Tab completion
    - `Sort` (`S`) — cycles `Name ↑` / `Modified ↓` / `Size ↓` / `Name ↓`
    - `Hidden` (`.` / `⌘.`) — toggles dot-files
  - Contextual clipboard paste (whenever Files clipboard is non-empty):
    - `Copy here` (`V`) or `Move here` (`V`) — shows count if >1 (e.g., `Copy 3 here`)
  - Contextual object actions (when rows are **marked**, OR when this `files.dir` is itself a **Preview child** under a parent list and is not a root `~` / `/`):
    - `Copy` (`P`), `Move` (`M`), `Rename` (`R` — single item only, hidden when ≥2 marked), `Delete` (`D`, `Tone::Alert` Vermilion), `Copy path` (`C`).
    - Preview shortcuts follow v2's rule: when focused on parent `files.dir` and previewing child `files.dir`/`files.card`, Preview chips show `Shift+<key>` (`⇧O`, `⇧P`, `⇧M`, `⇧R`, `⇧D`, `⇧C`, `⇧Y`).
  - While marks exist (`markedCount > 0`):
    - Object labels show counts (`Copy 3`, `Move 3`, `Delete 3`, `Copy 3 paths`), plus `Clear` (`Esc`).
  - Undo/Redo (`⌘Z` / `⇧⌘Z` when focused): triggers Files-scoped undo/redo (never needs a permanent footer chip unless desired; also accessible via macOS Edit menu / Help).
- **Actions (Bottom Action Bar — Pick Mode)**:
  - **Only** navigation & choosing: `Go to` (`G`), `Sort` (`S`), `Hidden` (`.`), `Clear` (when marked), and the caller's errand verb (e.g., **`Attach` (`⏎` / `A`)** or **`Attach 3`**).
  - All write verbs (`New dir`, `Copy`, `Move`, `Rename`, `Delete`, `Copy path`, `Copy here`, `Move here`) are **removed**.

### B. File Card Panel (`files.card`)
- **Modes**:
  1. **Normal disk file**: full metadata + viewer + file actions.
  2. **Picker preview**: opened from a `files.dir` in Pick Mode — shows viewer + caller's choose verb (e.g., `Attach`), hides write verbs.
  3. **Mail attachment viewer**: opened from `mail.thread` / `mail.draft` — shows attachment filename, MIME type, size, source message/draft reference + full shared viewer; actions are `Open` (`O`), `Copy` (`P` — puts cached file on Files clipboard so user can save it into any directory with `Copy here`!), `Copy path` (`C`), plus viewer controls (fit/zoom or play/pause). No `Rename`/`Move`/`Delete` on mail cache files!
- **Layout**:
  - `Header`: filename + subtle stats (kind, formatted size, modified date).
  - `PathBar` (inline rename input when `R` pressed; delete confirmation on Android; refusal banner).
  - `Meta`: real selectable path (plus `Symlink → <target>` when symlink, with Vermilion broken-target note if dangling).
  - `FileViewer` (or `RichDocument` for rendered Markdown).
- **Actions (Bottom Action Bar)**:
  - Standard disk card: `Open` (`O`), `Copy` (`P`), `Move` (`M`), `Rename` (`R`), `Delete` (`D`, `Tone::Alert`), `Copy path` (`C`).
  - Markdown toggle: `Raw` / `Rendered` (`R` when not renaming — wait: to avoid shortcut clash with `Rename (R)`, use **`V`** for `Raw` / `Rendered` view toggle, matching Mail's `V` Reader/Original view toggle!).
  - Image / PDF zoom: smooth pinch-to-zoom gesture (macOS trackpad `magnifyWithEvent:` / Android multi-touch) with two-finger double-tap or double-click toggle between Fit and 200% and 2D scroll/pan when zoomed (no footer zoom button clutter).
  - Video / Audio viewer action: `Play` / `Pause` (`Y`).
  - Global `⌘-`/`⌘+` panel width and `⇧⌘F` Fullscreen work automatically across all modes.

---

## 6. Safe Disk Semantics, Background Runs, Watcher & Undo

### A. Atomic No-Overwrite Disk Laws (`crates/files/src/ops.rs`)
Every write operation enforces strict data-safety guarantees:
1. **Roots are untouchable**: `~` and `/` can never be copied, moved, renamed, or deleted.
2. **No silent overwrite, ever**:
   - Regular file copy opens destination with `O_CREAT | O_EXCL` (`OpenOptions::create_new(true)`) and streams bytes + sets permissions through the claimed file descriptor (closing TOCTOU rename/symlink swaps).
   - Directory creation uses `std::fs::create_dir` (atomic claim; `new dir` never uses `create_dir_all`, so a typo fails cleanly rather than creating stray parent trees).
   - Rename/move uses:
     - **macOS**: `renamex_np(from, to, RENAME_EXCL)`.
     - **Android / Linux**: `renameat2(AT_FDCWD, from, AT_FDCWD, to, RENAME_NOREPLACE)`. On FUSE/sdcardfs when `ENOSYS`/`EINVAL`/`EOPNOTSUPP` is returned, never falls back to check+plain-rename; uses atomic `link()+unlink()` for non-directories or atomic `copy_path` (`O_CREAT|O_EXCL`/`mkdir`) + source removal.
   - **APFS Case-Only Rename**: Evaluated *before* directory containment (so renaming folder `Reports` → `reports` succeeds). Relaxing exclusive destination check requires same parent, Unicode case-fold equality (`from != to`), identical `(dev, ino)` via `symlink_metadata`, AND `nlink == 1` for regular files (hard links remain strictly refused!).
3. **Copy into same directory**: Automatically allocates a free sibling name (`notes.txt` → `notes copy.txt` → `notes copy 2.txt`; preserves extension, handles dotfiles like `.env` → `.env copy`). Batch copies track allocated destinations in-flight so two same-named files from different folders don't collide.
4. **Copy into self**: Refused using canonicalized paths when source is a real directory (`symlink_metadata(from).is_dir()`).
5. **Special files & symlinks**:
   - Symlinks are copied **as symlinks** (`read_link` + `symlink`), never dereferenced.
   - FIFOs, sockets, block/char devices are refused by name before opening (preventing infinite blocking on FIFO open).
6. **Partial copy cleanup**: If `copy_tree` fails *after* claiming the new destination root, it sweeps only the newly created partial destination (`remove_file`/`remove_dir_all`) — never sweeping a pre-existing destination owned by someone else, and never polluting Trash with half-made failures.
7. **Cross-filesystem move (`EXDEV`)**: Copies source to destination atomically first, then deletes/trashes source (macOS Trash; Android `remove_dir_all`/`remove_file` only after verified copy!). Once the copy has succeeded and destructive source removal begins, the completed destination is **never** deleted — if source removal fails midway (e.g. `EACCES` on a child), the destination is preserved intact and an honest error reports that the original partially remains.
8. **Delete semantics**:
   - **macOS**: Moves to OS Trash via `NSFileManager::trashItemAtURL:resultingItemURL:error:` and records the exact resulting Trash URL + `(dev, ino)` so Undo can move it straight back!
   - **Android**: Requires explicit user confirmation in UI before emitting `Effect::FilesRunOp { op: Delete { confirmed_permanent: true } }`. Executes permanent removal (`remove_file` for files/symlinks, `remove_dir_all` for dirs) and is **never** added to the undo stack.
9. **Test / Script Safety Guard**: `RealDisk::read_only()` refuses all writes and OS `open` calls. All automated unit, headless, GPUI, and JNI tests run exclusively on `MemDisk` or isolated `TempDir` fixtures — never touching `$HOME`.

### B. Sequential Background Runner & Global Progress Alert (`crates/files/src/runner.rs`)
- All write verbs (`New dir`, `Rename`, `Copy here`, `Move here`, `Delete`, plus Drag-and-Drop copies) enqueue a `FileRun` onto `FilesEngine`'s dedicated background worker thread — **zero disk writes on the UI thread**.
- Immediate pre-flight validation (invalid name containing `/`, `.` / `..`, root path, same name) fails synchronously in-panel before enqueueing.
- Runs execute **strictly sequentially** (FIFO), planning against the live disk when a run reaches the front of the queue.
- **Progress & Cancel**:
  - While a run is active, `FilesEngine` emits throttled progress updates (`FilesEvent::RunProgress { run_id, op_label, completed, total, current_name }`) surfaced in v2's persistent Bottom Action Bar **Actionable Global Alert**: e.g., `"Copying 12/340 · report.pdf [Cancel]"`.
  - Pressing **`Cancel`** carries the sampled `run_id`: finishes the single path currently in flight (never leaving a half-copied file), drops remaining paths in that run and any queued runs behind it, records an undo entry for whatever paths already landed (where undoable), and reports how far it got if partial/failed.
  - **Stale Panel Safety**: Each run tags `(origin_panel_id, origin_path)`. If the user navigated that panel elsewhere before completion, the result never overwrites its status, marks, or closes the new panel.
  - On **Rename** completion, the originating panel (if still on `from_path`) re-targets cleanly to `to_path`; other panels showing `from_path` refresh naturally via watcher/write counter.
  - On **Delete** completion, if the focused/previewed `files.card` was showing a deleted path, the parent `files.dir` advances cursor + Preview in `last_move_dir` (or closes the card if unparented).

### C. Files-Scoped Undo / Redo Stack
- Maintained inside `FilesEngine` (bounded depth: 50 entries; survives across different `files.dir`/`files.card` panels in the session; cleared on process exit — never persisted to SQLite).
- Dispatched when the user presses `⌘Z` (Undo) or `⇧⌘Z` (Redo) while **any `files.dir` or `files.card` panel is focused**.
- Each `UndoStep` stores per-item `(dev, ino)` `FileId`s recorded when the op landed:
  | Operation | Undo Action | Precondition (Refuses & Expires if Violated) |
  |---|---|---|
  | `Rename(from → to)` | Move `to → from` | `file_id(to) == recorded` AND (`from` free OR case-only same `(dev, ino)`) |
  | `Move(from → to)` | Move `to → from` | `file_id(to) == recorded` AND `from` free |
  | `MakeDir(path)` | `remove_dir(path)` | `file_id(path) == recorded` AND directory is empty |
  | `Copy(src → dst)` *(macOS only)* | `trash(dst)` | `file_id(dst) == recorded` |
  | `Delete(path → trash_path)` *(macOS only)* | Move `trash_path → path` | `file_id(trash_path) == recorded` AND `path` free |
  | `Delete` *(Android permanent)* | **Not undoable** | Never recorded on stack |
  | `Copy` *(Android, no Trash)* | **Not undoable** | Never recorded on stack |
- Batch reversals attempt every item in the batch, restore consumed marks on the originating listing if still open, and report any items that could not be reversed via Global Alert / inline status.

### D. Per-Directory Non-Recursive FS Watcher (`crates/files/src/watcher.rs`)
- Watches **only** the exact directories currently open in `files.dir` panels and the parent directories of open `files.card` panels (ref-counted; immediately unwatched when closed).
- **Non-recursive**: background builds or git activity three levels down never trigger directory re-reads.
- **Backends**:
  - **macOS**: CoreServices `FSEvents` (filtered to watched directories + parent dir of moved/deleted watched dirs + symlink target re-check on each delivery).
  - **Android / Linux**: `inotify` (`IN_CREATE | IN_DELETE | IN_MOVED_FROM | IN_MOVED_TO | IN_ATTRIB | IN_MODIFY | IN_DELETE_SELF | IN_MOVE_SELF`).
  - **Tests / Headless**: `Unwatched` (refreshes deterministically on app writes & explicit test signals only).
- **Double Coalescing**: Platform coalesces bursts; `FilesEngine` bumps each affected directory's monotonic revision once per burst and wakes the UI thread — a 1,000-file external copy causes a handful of coalesced refreshes, never 1,000 re-reads. On event-queue overflow, marks all watched dirs stale and re-registers watches.
- `files.card` checks `stat()` (`(dev, ino, size, mtime)`) before re-decoding images/PDFs so unrelated writes in the same folder never re-decode an unchanged file!

---

## 7. Universal File Viewer Technical Design

### A. Content Classification & Limits (`crates/files/src/preview.rs`)
- **Text / Code / Markdown**: Read up to `64 KiB` (`TEXT_PREVIEW_MAX`). If bytes contain NUL in the first 8 KiB, treat as binary instead of garbled text. `.md`/`.markdown` render via `superapp_core::markdown::parse_markdown` → `RichDocument` (default) with `V` toggle to raw monospace.
- **Images**: Up to `20 MiB` (`IMAGE_PREVIEW_MAX`). Decode decision follows **magic bytes** (PNG, JPEG, WebP, GIF), not just extension. Read dimensions fast via `imagesize` before full decode. Fit modes: `FitPage` (default — whole image visible), `FitWidth`, custom zoom (`25%..=400%`), pinch-to-zoom around cursor/midpoint, drag/scroll to pan.
- **PDF (`crates/files/src/pdf.rs` — `hayro`)**:
  - Up to `64 MiB` (`PDF_PREVIEW_MAX`; reads `MAX + 1` bytes to catch oversized files even if `stat` size is 0).
  - Single-parse document handle in `FilesEngine` publishes all page dimensions & rotations immediately so the continuous vertical layout stabilizes before page bitmaps arrive.
  - **Rasterization**: Prioritizes visible pages first, preloads ±1 adjacent page, 1 active render job at a time (cancels obsolete zoom/scroll jobs via generation counter), LRU working set capped at **96 MiB**, single bitmap ≤ **32 MiB** and ≤ **4096 px** edge, up to 4 px/PDF pt (crisp on Retina & Fold 8).
  - **Text Selection & Copy**: On-demand Unicode + glyph quad + line hitbox extraction via `hayro` interpreter (8 MiB / 64-page text cache, 2 MiB per-page cap). Drag to select across pages, double-click word, triple-click line, shift-click extend, `⌘C` copies (extracting uncached pages on worker with progress indicator, 8 MiB copy cap, cancelled if selection changes or panel closes), `⌘A` selects document. On Android Fold 8: long-press word to select, drag handles to extend, copy bar/button.
  - **Links**: Extracts HTTP/HTTPS/mailto URI annotations and internal page/named destinations transformed through page crop & rotation. Hover shows pointing hand on macOS; drags/pinches never fire links; executable/local-file PDF actions are strictly ignored.
  - **Android Binary Bitmap Bridge**: `AppSnapshot` JSON carries ONLY page geometry & `doc_id`. Compose fetches rendered page bitmaps off the UI thread via direct JNI (`nativeRenderPdfPage(docId, pageIndex, widthPx, heightPx, targetBitmap): Boolean` using `AndroidBitmap_lockPixels`), keeping JSON snapshots tiny and scroll at 120 FPS!
- **Video & Audio (`Media` viewer)**:
  - Recognized extensions: video (`mp4`, `m4v`, `mov`, `webm`, `mkv`), audio (`mp3`, `m4a`, `aac`, `wav`, `flac`, `ogg`, `oga`, `opus`).
  - **Strict One-at-a-Time Coordinator**: Starting playback on any panel pauses any currently playing panel across all Loci. Closing a panel, switching Locus, entering Overview (optional pause on zoom-out or continue smoothly — pause on Locus switch & panel close is mandatory), or scrolling the video box wholly off-screen pauses and releases active decoder handles while preserving playback position!
  - **macOS Native Implementation**:
    - `AVPlayer` + `AVPlayerItemVideoOutput` (`kCVPixelBufferPixelFormatType_32BGRA`): hardware-accelerated VideoToolbox video + native audio clock. On each new frame (driven by display-cadence timer while playing), copies pixel buffer into an `Arc<RenderImage>` and swaps the lightweight image reference in GPUI — **zero `NSView` / `AVPlayerLayer` overlay**, guaranteeing perfect clipping, scroll occlusion, and 120 FPS `ScaledSubtree` Overview zoom!
    - For `.ogg`/`.oga`/`.opus` on macOS (which AVFoundation doesn't play): worker decodes Ogg/Opus frames to PCM (`ogg` + `opus`) and plays through a lightweight CoreAudio `AudioQueue` / `AVAudioEngine` single-slot mixer with accurate playback position & seek!
  - **Android Fold 8 Implementation**:
    - `android.media.MediaPlayer` bound to Compose's **`AndroidEmbeddedExternalSurface`** (`TextureView`-backed `RenderNode`, natively supporting MP4/M4V/MOV/WebM/MKV/MP3/M4A/AAC/WAV/FLAC **and** Ogg/Opus). Unlike `SurfaceView`, `AndroidEmbeddedExternalSurface` participates in Compose's `RenderNode` graph so rounded corners, scroll clipping, and 120 FPS `placeWithLayer` Overview zoom work without black holes or z-order tearing!
    - Audio-only files render the monochrome transport strip alone (Play/Pause button, scrubbable hairline, `elapsed / total` time).
- **Archive Peek**:
  - `.zip` (via `async_zip` / central directory read) and `.tar` / `.tar.gz` / `.tgz` (via `flate2` + tar header scan): lists up to 200 entries (path, dir/file, uncompressed size) with a hard compressed-read & decompression-ratio guard (zip-bomb safe — never writes to disk!).

---

## 8. Mail Integration & External Drag-and-Drop

### A. Viewing Mail Attachments in `files.card`
- Clicking/tapping an attachment chip in `mail.thread` (or `mail.draft`):
  - If `chip.local_path` is already cached on disk → immediately opens a joined child `files.card` in **Attachment Mode** (`PanelKey::new("files.card", "att:<cache_path>")` with display metadata from `AttachmentChip`).
  - If not yet cached → emits `Effect::MailDownloadAttachment`, and upon `MailEvent::AttachmentReady { local_path, .. }` opens/populates the joined child `files.card` (instead of blindly launching an external app!).
  - Pressing `O` (`Open`) inside an attachment `files.card` calls `open_attachment_safely` on macOS (revealing risky executables/scripts/installers in Finder via `open -R` rather than executing!) and `FileProvider` `ACTION_VIEW` on Android.
  - Pressing `P` (`Copy`) places the cached attachment path on the Files internal clipboard so the user can jump to any `files.dir` (e.g., `~/Downloads` or a project folder) and press `V` (`Copy here`) to save it!

### B. Selecting Mail Attachments (3 Flows + OS Fallback)
1. **In-App Files Picker (`Attach` / `A` in `mail.draft`)**:
   - Opens `files.dir` at `~` (or last browsed dir in this session) joined as a child panel of `mail.draft` in **Pick Mode** with errand `{ verb: "Attach", allow_files: true, allow_dirs: false, allow_multiple: true, max_file_bytes: 25 MiB }`.
   - Navigating into subdirectories or previewing `files.card` preserves Pick Mode.
   - Pressing `Attach` (`A` / `⏎` on a file or `A` with marked files) validates every chosen path (refuses directories and files > 25 MiB on the inline status line), delivers the files to `mail.draft` via `ShellState::deliver_picker_selection(asker_panel_id, paths)`, closes the outermost picker panel (and any child pickers under it), and returns focus to `mail.draft`.
   - If the caller `mail.draft` was closed or detached (orphan picker), Pick Mode displays *"Open this from the panel that asked for it"* and refuses choosing.
2. **Files Clipboard (`Attach from Files` in `mail.draft`)**:
   - Whenever `FilesClipboard` holds ≥1 file path, `mail.draft` surfaces an `Attach from Files` chip (showing count) that attaches those files directly without opening a picker.
3. **External OS Drag-and-Drop**:
   - **macOS GPUI**:
     - `mail.draft` panel registers `.on_drop::<gpui::ExternalPaths>(...)` (with subtle `2px` monochrome drop-target frame highlight while dragging over): validates files (regular files ≤ 25 MiB; warns inline if directories/oversized items were skipped) and attaches them directly to the draft.
     - `files.dir` panel registers `.on_drop::<gpui::ExternalPaths>(...)`: queues a safe background `Copy` run of dropped external paths into that directory (respecting all no-overwrite / auto-suffix / copy-into-self rules!).
   - **Android Fold 8 Compose**:
     - `mail.draft` and `files.dir` register `Modifier.dragAndDropTarget` accepting `ClipDescription.MIMETYPE_TEXT_URILIST` / file MIME types, calling `activity.requestDragAndDropPermissions(event)`, copying dropped content URIs into attachment cache (for `mail.draft`) or target directory via safe `O_EXCL` stream (for `files.dir`), with monochrome border feedback while hovering.
4. **System Picker Fallback (`System Picker` / `⇧A` in `mail.draft`)**:
   - Retains existing `Effect::PickAttachment` (`NSOpenPanel` on macOS / SAF `OpenDocument` on Android) for picking from external/cloud document providers (e.g., Android Photos / Google Drive) without leaving Superapp.

---

## 9. Agent Tools (`FILES_APP`) & Panel Context

Registered declaratively in [crates/core/src/registry.rs](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/files/crates/core/src/registry.rs) as `FILES_APP: AppDescriptor` (`tables: &[]`, `panel_kinds: &[files.dir, files.card]`):

| Action | Gate | Lane | Behavior & Safety Contract |
|---|---|---|---|
| `files.list` | `AutoRun` | `BackgroundWorker` | Lists one directory (`dir`, optional `include_hidden: bool`). Caps response at **500 entries** (with `truncated: true`, `total_count`). Returns `name`, `is_dir`, `is_symlink`, `size_bytes`, `modified_iso`, `kind`. |
| `files.read` | `AutoRun` | `BackgroundWorker` | Reads one file (`path`, optional `offset: u64`). Text/code/CSV/JSON/MD: 64 KiB paginated UTF-8 (`content`, `offset`, `next_offset`, `truncated`, `total_bytes`). Images (PNG/JPEG/WebP/GIF ≤ 20 MiB): returns metadata + `StoredMediaRef` (`block_kind: "image"`) so Claude sees the picture natively. PDFs ≤ 15 MiB: returns metadata + `StoredMediaRef` (`block_kind: "document"`) for native Anthropic PDF reading; PDFs 15–64 MiB: extracts paginated text via `hayro`. Archives: returns bounded entry listing. Other binaries: returns metadata + kind. |
| `files.mkdir` | `AskApproval` | `BackgroundWorker` | Creates one directory (`path`, single-level `create_dir`, refuses roots/existing). Origin-device only. |
| `files.rename` | `AskApproval` | `BackgroundWorker` | Renames one file/dir in place (`path`, `name` — single segment, refuses `/`, `.`, `..`, roots, clashes; supports APFS case-only). Updates open panels on `path`. Origin-device only. |
| `files.move` | `AskApproval` | `BackgroundWorker` | Moves `path` into `dest_dir` (keeps basename, refuses clash/root/into-self, handles `EXDEV`). Origin-device only. |
| `files.copy` | `AskApproval` | `BackgroundWorker` | Copies `path` into `dest_dir` (auto-suffixes only if `dest_dir == parent(path)`, refuses clash/root/into-self/special files). Origin-device only. |
| `files.trash` | `AskApproval` | `BackgroundWorker` | On **macOS**: moves `path` to OS Trash (recoverable + undoable). On **Android**: approval card explicitly warns **"PERMANENT DELETE (Android has no Trash — cannot be undone)"** before deleting! Refuses roots. Origin-device only. |
| `files.write` | `AskApproval` | `BackgroundWorker` | Creates or replaces a UTF-8 text file (`path`, `text`, max **1 MiB**; optional `create_only: bool`). Uses atomic staged temp file + rename, preserves permissions on existing file, refuses dirs/roots. Origin-device only. |

- **Origin-Device Enforcement**: Because all 6 write actions have `ActionGate::AskApproval`, `SYNC_SPEC.md`'s existing origin-device approval guard automatically prevents a remote device from approving filesystem writes on another machine (remote devices see full inspected arguments + Refuse only).
- **Live UI Refresh**: Every agent filesystem write bumps `FilesEngine`'s write counter (and re-targets/closes affected open panels on rename/trash), so open `files.dir` / `files.card` panels reflect agent edits immediately.
- **Panel Context (`⌘I` / `⇧⌘A`)**:
  - `files.dir`: includes display path, real OS path, sort order, active filter, hidden toggle, entry count, visible sample (up to 30 names), marked paths, and Files clipboard contents.
  - `files.card`: includes display path, real OS path, kind, MIME type, size, modified timestamp, symlink target (if any), and text excerpt / image dimensions / PDF page count & current page / media duration.

---

## 10. Phased Implementation Plan & Verification Bar

Each milestone ends with `./scripts/verify.sh --fast` (and `--full` / Android deploy where applicable) green with zero warnings:

- **M1 — `crates/files` Core, Safe Disk Ops, Watcher, `ListView` Filter Ops & `files.dir` (macOS + Android)**
  - Create `crates/files` (`Disk`, `RealDisk` macOS + Android `renameat2`, `MemDisk`, `path`, `ops`, `runner`, `watcher` FSEvents + inotify, `demo`).
  - Extend `crates/core/src/listview/query.rs` with `Numeric` (`@size`) and `Date` (`@modified`) comparison ops + `@hidden` switch.
  - Add `Brick::PathBar`, `PanelState::FilesDir`, `files_model.rs`, `state/files_ops.rs`, Files clipboard, `(dev, ino)`-verified Files undo/redo, and Actionable Global Alert progress + `Cancel`.
  - Wire `crates/desktop` (`files_host.rs`, `render_files.rs`, `NSFileManager::trashItemAtURL:`) and `crates/android-jni` + `android/` (`MANAGE_EXTERNAL_STORAGE` grant flow, `FileProvider` `external-path`, Android confirmation-gated permanent delete).
  - *Tests*: Exhaustive unit tests for no-overwrite, APFS case-only rename, `EXDEV`, symlink copy, FIFO refusal, same-dir copy suffix, `(dev, ino)` undo expiration, cancellation, watcher coalescing, `ListView` numeric/date filters, headless + GPUI + Android JVM tests.

- **M2 — Shared File Viewer (`files.card`): Text, Code, Markdown, Images, Archives & Mail Attachment Viewing**
  - Add `Brick::FileViewer`, `PanelState::FilesCard`, `crates/files/src/preview.rs` (text 64 KiB + binary NUL check, Markdown `RichDocument` + `V` raw toggle, Images magic-sniff + fit/zoom/pan, zip/tar/tgz bounded archive peek).
  - Render `FileViewer` in GPUI Metal (`render_files.rs`) and Fold 8 Compose (`FilesBricks.kt`).
  - Wire Mail attachment click (`mail.thread` & `mail.draft`) → open joined child `files.card` in Attachment Mode (safe OS `Open`, `Copy` to Files clipboard, `Copy path`).
  - *Tests*: Misnamed PNG-as-JPG decoding, NUL binary detection, zip-bomb/entry-cap bounds, Mail attachment → `files.card` E2E on desktop & JNI.

- **M3 — Native PDF Viewer (`hayro`) + Inline Video & Audio Playback**
  - Add `crates/files/src/pdf.rs` (`hayro` parser, prioritized page rasterizer with 96 MiB LRU, on-demand text extraction + cross-page copy, link annotation resolver).
  - Implement GPUI Metal PDF canvas (continuous scroll, zoom/pan, text selection, link hover/click) and Android Compose PDF canvas (direct binary JNI `Bitmap` bridge, long-press selection, link taps).
  - Implement Video & Audio playback: macOS `AVPlayer` + `AVPlayerItemVideoOutput` → `RenderImage` + `ogg`/`opus` CoreAudio decoder; Android `MediaPlayer` + `AndroidEmbeddedExternalSurface`; strict one-at-a-time playback coordinator & scrub hairline.
  - *Tests*: PDF multi-page/rotation/oversized/corrupt/link/text-selection tests, one-at-a-time media pause invariants, `--bench-overview` **≥ 60 FPS / 0 dropped** with open PDF/Image/Video panels.

- **M4 — In-App Files Picker Mode, External Drag-and-Drop & Mail Compose Integration**
  - Implement generic `PickerTarget` protocol in `crates/core` + Pick Mode on `files.dir` & `files.card` (propagation, orphan detection, validation, auto-close & focus return).
  - Wire `mail.draft`: `Attach` (`A`) → in-app Files Picker, `Attach from Files` (Files clipboard), `System Picker` (`⇧A` fallback).
  - Wire external Drag-and-Drop: GPUI `on_drop::<ExternalPaths>` on `mail.draft` & `files.dir`; Android Compose `dragAndDropTarget` on `mail.draft` & `files.dir`.
  - *Tests*: Picker walk → subdir → card → choose → close/focus E2E, orphan picker refusal, clipboard attach, external drop attach & drop copy E2E.

- **M5 — Agent Tools (`FILES_APP`), Panel Context, Polish & Cross-Model Hardening**
  - Register `FILES_APP` in `AppRegistry` with all 8 `files.*` tools (`AutoRun` reads, `AskApproval` origin-only writes, native Anthropic `image` & `document` PDF blocks + `hayro` fallback for 15–64 MiB PDFs, Android permanent-delete approval wording).
  - Wire `files.dir` & `files.card` Panel Context (`⌘I` / `⇧⌘A`) and verify Custom Panel `actions.call` integration.
  - Run full `./scripts/verify.sh --full`, cross-model review (Claude + Codex), and deploy/live-smoke APK on Samsung Galaxy Fold 8 (`R3GL70B5D3N`).
