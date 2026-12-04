# Superapp v2 — Automated Testing & Verification Framework

> **Goal:** Catch keyboard-scrolling, layout/clipping, interactive UX state, media/image painting, Android DTO drift, and mail wire-protocol/sync bugs **deterministically in automated tests** — never relying on manual live testing to discover trivial regressions.

---

## 1. Why Previous Tests Missed Real Bugs (Postmortem)

Before this framework, the repository had strong pure-Rust unit tests (`superapp-core` + `superapp-mail`) and `--headless` state tests, yet four classes of user-visible bugs still slipped into live builds:

1. **Keyboard scrolling failed in real views** (`ListView`, `MailThread`, `ContextInspector`, overlays):
   State-only tests proved `cursor_index` changed without mounting `SuperappShell` in GPUI, running real layout/prepaint, checking `ScrollHandle` / `UniformListScrollHandle` offsets, or verifying the selected row's painted bounds lay inside the visible clip.
2. **Interactive UX state transitions were untested across platforms** (auto-read / "viewed" state, 650ms dwell cancellation, manual unread protection, dynamic footer labels):
   Dwell lived in desktop-only `Instant::now()` inside a 500ms polling loop (missing on Android and untestable deterministically).
3. **Mail images stayed stuck on loading placeholders**:
   HTML parsing was unit-tested in isolation, but nothing drove `ShellState` → `Effect::MailFetchImages` / `cid:` fetch → `MailEngine` → media transport → disk cache → `db::patch_doc_image_paths` (including `DocBlock::Table`, trackers, failures) → `view_cache` invalidation → GPUI image asset decode & paint.
4. **Live provider protocol & sync regressions** (`JMAP invalidArguments` on `header:List-Unsubscribe:asText`, RFC 8620 §5.5 server-clamped limits, 180-message/500-thread caps, unwanted eager attachment downloads):
   `jmap.rs`, `gmail.rs`, and `engine.rs` had no local protocol-contract HTTP fixtures exercising real wire payloads, multi-page pagination, delta changes, or request/byte accounting.

---

## 2. Five-Layer Architecture

Every automated layer runs **offline (`--locked --offline`), with zero external network egress, zero wall-clock test sleeps, and zero access to real user Keychain/DB directories**.

```text
┌────────────────────────────────────────────────────────────────────────────┐
│ Layer 5: Unified Quality Gate (`scripts/verify.sh`)                        │
│   --fast | --desktop | --android | --full | --live (opt-in real servers)   │
│   Enforces: feature-exclusion guard, non-empty suite inventory, timings    │
├────────────────────────────────────────────────────────────────────────────┤
│ Layer 4: Native macOS Metal Smoke, Controlled Perf Gate & Android Lane     │
│   - `superapp-desktop --smoke-window` (real Metal/CoreText, >4096px img,   │
│     60 images, real IME letter shortcuts, non-blank scene/decode check)    │
│   - `superapp-desktop --bench-overview` (p95 render_cpu_ms <= 2.0ms gate)  │
│   - `crates/android-jni` per-runtime MailEngine E2E + Rust->Kotlin STRICT  │
│     golden AppSnapshot DTO tests + pure Kotlin cursor-scroll unit tests    │
├────────────────────────────────────────────────────────────────────────────┤
│ Layer 3: Real GPUI Visual & Input Integration (`crates/desktop/tests/`)    │
│   - Single test binary (`tests/suite.rs`) mounting REAL `SuperappShell`    │
│     inside headless `gpui::VisualTestContext` with `MacTextSystem` (macOS) │
│   - Exhaustive scroll-matrix over EVERY `OverlayMode` & scrollable panel   │
│     using live row prepaint bounds & clip intersection (zero fake math)    │
│   - Full-stack GPUI + real `MailEngine` + `mail-test-support` servers,     │
│     auditing shared `ImageViewState` AND actual GPUI painted image sprites │
├────────────────────────────────────────────────────────────────────────────┤
│ Layer 2: Wire-Protocol & Engine Integration (`crates/mail/tests/suite.rs`) │
│   - Shared dev-only crate `crates/mail-test-support`                       │
│     (`MockJmapServer`, `MockGmailServer`, `MockMediaServer`)               │
│   - RFC 8620/8621 header-form table, server-clamped limits, exact ID sets, │
│     request-shape goldens, strict download/endpoint deny-list until idle   │
├────────────────────────────────────────────────────────────────────────────┤
│ Layer 1: Pure Core & SQLite Unit Invariants (`crates/core`, `crates/mail`) │
│   - Logical-clock auto-read dwell state machine (shared Desktop + Android) │
│   - FTS5, HTML policy/SSRF, MIME, generation CAS, >500-thread DB hydration │
└────────────────────────────────────────────────────────────────────────────┘
```

---

## 3. Mandatory Production Seams (Prerequisites for Determinism)

Tests MUST NEVER touch real user state, block test executors, or rely on wall-clock sleeps. The following clean production seams are required before writing Layer 2/3 tests:

### 3.1 Core Logical-Clock Auto-Read Dwell & Draft Autosave Debounce (`crates/core`)
- Move BOTH the 650ms auto-read dwell timer (`has_user_interacted`, `manual_unread_thread`, Overlay/Overview/window-focus guards) AND the 1.5s draft autosave debounce (`last_draft_edit_ms`) into `ShellState` using logical milliseconds (`u64`):
  - `note_user_interaction(&mut self, now_ms: u64)`
  - `tick_auto_read(&mut self, now_ms: u64, window_active: bool) -> bool`
  - `next_auto_read_deadline_ms(&self) -> Option<u64>`
  - `note_draft_edited(&mut self, now_ms: u64)` / `tick_draft_autosave(&mut self, now_ms: u64) -> usize`
- **Clock sources:** Desktop computes `now_ms` from `cx.background_executor().now() - base` (controllable by GPUI `advance_clock`); Android passes `SystemClock.uptimeMillis()` via a lightweight tick command.
- **Result:** Both macOS Desktop and Android Galaxy Fold 8 share identical read/unread & autosave semantics, and Layer 1 verifies cold-boot, click=0ms, 650ms dwell, quick `A→B` cancellation, manual unread protection, stale-hydration protection, Overlay/Overview suppression, and discard-cancels-autosave in microseconds.

### 3.2 Desktop `ShellDeps` Seam & Non-Blocking Async Wakeup (`crates/desktop`)
- Replace implicit production side effects in `SuperappShell::new_with_options` with an explicit `ShellDeps` struct:
  - `mail_mode: MailRuntimeMode` (`Production` | `Injected(Arc<MailEngine>)` | `Disabled`)
  - `os: Rc<dyn OsHooks>` wrapping **every** `macos::*` call reachable from shell code (`open_url`, `open_file`, `open_attachment`, `pick_attachment`, `drain_mailto_urls`, and `is_control_key_currently_pressed` — eliminating live `+[NSEvent modifierFlags]` nondeterminism in tests!).
  - `anim_mode: AnimMode` (`Smooth` in production; `Instant` in deterministic geometry tests so camera/sidebar/overview springs settle immediately even though `TestWindow::on_request_frame` is a no-op!).
- **Async GPUI Wakeup:** Replace the blocking `Condvar::wait_timeout(500ms)` loop in `crates/desktop/src/shell/mail_host.rs` with an async `futures::channel::mpsc` wakeup receiver + `cx.background_executor().timer(...)`. This keeps 0% idle CPU in production and prevents deadlocking GPUI's single-threaded `TestDispatcher::run_until_parked()`.

### 3.3 `MailEngine` Deterministic Scheduler, Idle Barrier, Clean Shutdown & Safe Test Transport (`crates/mail`)
- **Runtime Topology (Zero Deadlocks / Zero Tokio Drop Panics):**
  - `crates/mail-test-support` runs all mock HTTP servers (`MockJmapServer`, `MockGmailServer`, `MockMediaServer`) on their **own dedicated background thread + Tokio runtime**.
  - All Layer 2, Layer 3, and JNI tests are plain synchronous `#[test]` or `#[gpui::test]` functions — never `#[tokio::test]` holding a blocking `wait_idle()` on the mock server's thread or dropping `MailEngine`'s owned runtime inside an async context.
- **Manual/Driven Test Scheduler (`EngineSchedule` on `MailEngineConfig`):**
  - Production uses standard periodic timers (`sync_interval = Some(30s)`, `send_tick = Some(1s)`, `img_flush = Some(200ms)`, `backfill_batch_delay = 120ms`, `hydrate_throttle = 1500ms`).
  - Tests set `sync_interval = None`, `send_tick = None`, `img_flush = None` (manual driving via `trigger_sync()`, `step_send_tick(now_ms)`, `flush_images_now()`, `backfill_batch_delay = 0ms`) so recurring background timers NEVER keep `wait_idle()` busy or make request counts nondeterministic!
- **Pre-Spawn Job Tracking + `wait_idle(timeout)` + Explicit `shutdown()`:**
  - Increment the active-job counter synchronously **before** queuing commands (`dispatch_effect`, `trigger_sync`, worker self-sends) or spawning child tasks, and decrement ONLY **after** `push_event` + `on_wake` return (counting `image_hydrate_dirty` / pending hydrations as active work, while excluding future scheduled backoff timers).
  - Expose `MailEngine::wait_idle(&self, timeout: Duration) -> Result<EngineIdleStats, String>` and `MailEngine::shutdown(&self)` (sending explicit `EngineCmd::Shutdown`, dropping the worker's `self_tx`, and calling `rt.shutdown_timeout`) under `feature = "test-harness"` so temp dirs delete cleanly with zero races.
  - Layer 3 `harness.settle()` runs a bounded fixpoint `{ run_until_parked(); engine.wait_idle(); }` until both engine event seq and shell effect count stabilize (10s cap + diagnostic dump), and **bans** GPUI `block()` / `condition()` calls that auto-advance the fake clock and silently fire 650ms dwell!
- **Per-Account Gmail Base URL + Test-Only Token Endpoint (No Token-Exfil Override):**
  - `gmail.rs` uses `acc.api_url` (stored per account in SQLite, defaulting to `GMAIL_API_BASE`). Production builds strictly require `https://gmail.googleapis.com/...` before sending OAuth bearer tokens; loopback HTTP URLs are accepted ONLY under `#[cfg(feature = "test-harness")]`.
  - OAuth token refresh stays hardcoded to `GOOGLE_TOKEN_URL` in production; `#[cfg(feature = "test-harness")]` allows a per-engine `gmail_token_url` override so refresh flows run 100% offline.
- **Feature-Gated Media Transport (Zero Weakening of HTML/SSRF Policy):**
  - Fixture HTML uses public-shaped **HTTP** URLs (e.g. `http://cdn.fixture-mail.example.com/hero.png`) so `html/policy.rs::is_public_url` runs **100% unmodified** AND connects cleanly to the plain-HTTP `MockMediaServer` without TLS handshake mismatch (note: HTTPS TLS termination is covered separately by real-provider `--live` checks).
  - Under `#[cfg(feature = "test-harness")]` ONLY, `MailEngineConfig` accepts an exact `(scheme, lowercase_host, port) -> SocketAddr` `MediaHostOverrides` map applied via `reqwest::ClientBuilder::no_proxy().resolve_to_addrs(...)` inside `images.rs::resolve_public_target` (revalidating every redirect hop!).
  - Separate unit tests prove the production resolver STILL rejects `127.0.0.0/8`, `10.0.0.0/8`, `169.254.0.0/16`, `::1`, IPv4-mapped IPv6, and private-IP redirects even when `test-harness` is compiled.
- **Feature Gating Hygiene & Release Guard:** Because `#[cfg(test)]` is invisible to `crates/*/tests/`, test-only hooks are gated behind `feature = "test-harness"` enabled ONLY in `[dev-dependencies]`. A sentinel string (`SUPERAPP_TEST_HARNESS_SENTINEL`) is compiled only under `test-harness`, and `scripts/verify.sh` verifies fail-closed (checking BOTH `cargo tree` normal+build graphs for `superapp-desktop` and `superapp-android-jni`, AND `strings` on the release binaries) that `test-harness` NEVER enters production artifacts!

### 3.4 Vendored `third_party/gpui` Slim `test-support` + Real Text/Paint Probes
- Enable a slim `test-support` feature in `third_party/gpui/Cargo.toml` (`test-support = ["collections/test-support", "rand", "http_client/test-support"]`, omitting `util/test-support`/`git2`, `leak-detection`, `wayland`, `x11`), swapping the 4 `backtrace::Backtrace` calls in `platform/test/dispatcher.rs` to `std::backtrace::Backtrace` (note: adding workspace member `crates/mail-test-support` updates `Cargo.lock` once, then all runs use `--locked --offline`).
- **Real Headless CoreText on macOS:** On `#[cfg(target_os = "macos")]`, wire `TestPlatform::new` to use `MacTextSystem::new()` instead of `NoopTextSystem` so wrapping, line heights, truncation, and `max_offset` match production macOS layout identically!
- **Real Painted Scene & Row Bounds Accessors:** Expose minimal `#[cfg(any(test, feature = "test-support"))]` accessors on `TestWindow`/`Window` to inspect actually painted `PolychromeSprite` / image draws (source identity + nonzero bounds + clip intersection) and prepainted list row bounds (using dynamic `String` keys including `panel_id`; missing expected row bounds FAIL the test rather than silently skipping!).

### 3.5 Per-Runtime `MailEngine` Injection in `crates/android-jni`
- Store `engine: Option<Arc<MailEngine>>` and wake sequence inside `BridgeRuntime` (falling back to global `MAIL_ENGINE` only in production JNI entrypoints) so parallel Rust JNI integration tests run completely isolated.

---

## 4. Shared Dev-Only Mock Harness (`crates/mail-test-support`)

A workspace dev-only library crate (`crates/mail-test-support`) shared by `crates/mail`, `crates/desktop`, and `crates/android-jni` integration tests, built on `tokio::net::TcpListener` with proper HTTP/1.1 framing (Content-Length & chunked request parsing, fail-fast on unexpected routes/panics, and deterministic request barriers for race testing):

1. **`MockJmapServer` (RFC 8620 / RFC 8621 Contract Fixture)**:
   - Serves `/jmap/session`, `/jmap/api`, `/jmap/download/{accountId}/{blobId}/{name}`, `/jmap/upload/{accountId}`.
   - Encodes the **RFC 8621 §4.1.2.2 header-form table as data**: rejects `:asText` on structured RFC 5322 / RFC 2369 headers (`List-Unsubscribe`, `From`, `To`, `Date`, `Message-ID`, `In-Reply-To`, `References`) with authentic JMAP `invalidArguments`, while allowing `:asText` (and raw form) on non-RFC 5322/2369 headers such as RFC 8058 `List-Unsubscribe-Post` (testing both negative and positive cases!).
   - Supports:
     - **RFC 8620 §5.5 server-clamped `limit`** (e.g. client asks 150, server clamps response to 25 with `total: 650` — proves backfill does NOT stop early!).
     - Opaque independent `queryState` vs `Email` `state`, partial `Email/get` `notFound`, tied `receivedAt` timestamps, anchor deletion (`anchorNotFound`), `cannotCalculateChanges`, HTTP 429/500, and mid-backfill mutations.
     - Seeded deterministic pathological fixtures: **650+ messages** across all 5 folders + Drafts, multi-message threads, duplicate subjects, unicode/RTL, nested tables with images, inline `cid:` parts, non-inline attachments, unopened `srv-*` drafts with attachments, and identical remote IDs across two accounts.
     - **Strict accounting & deny-list:** tracks exact request counts per method, endpoint deny-list (`/download/` MUST be 0 during routine sync, even after quiescence!), total response bytes under budget, and golden snapshots of emitted JMAP request shapes.

2. **`MockGmailServer` (Gmail REST API v1 Contract Fixture)**:
   - Serves `/profile`, `/settings/sendAs`, `/threads`, `/threads/{id}`, `/threads/{id}/modify`, `/threads/{id}/trash`, `/messages/{id}?format=full`, `/messages/batchDelete`, `/messages/{id}/attachments/{attId}`, `/history`, `/drafts`, `/drafts/{id}`, `/drafts/send`, and OAuth token refresh.
   - Validates `includeSpamTrash=true`, multi-page `nextPageToken` pagination across `/threads`, `/history`, and `/drafts` (including drafts on middle pages!), HTTP 404 expired `historyId`, HTTP 400 stale `pageToken`, HTTP 429 backoff retry, volatile `attachmentId` refresh, stable in-place `PUT /drafts/{id}`, and distinguishes display-body parts vs user attachments.

3. **`MockMediaServer` (Real Raster & Edge-Case Media Fixture)**:
   - Serves dynamically encoded valid `PNG`, `JPEG`, `GIF`, `WebP` rasters, a `1×1` PNG tracking pixel **without** HTML `width="1" height="1"` attributes (forcing real raster-decoder tracker blocking!), `HTTP 404`, `302` redirect to valid PNG, HTML disguised as `.png`, oversized streams, corrupted cache files, and a `>4096px` tall image.

---

## 5. Concrete Test Suites & Assertions

To avoid relinking GPUI + Metal repeatedly, each crate uses **one integration test binary** (`tests/suite.rs` with submodules):

### 5.1 Layer 2 — `crates/mail/tests/suite.rs`
- `jmap_unlimited_sync_clamped_limit_and_exact_ids`: 650 messages, server-clamped page limit 25, tied timestamps, multi-account duplicate remote IDs → asserts **exact expected ID set** (not just count!), `backfill_done == true`, `/download/` count `== 0` **after `wait_idle()`** (including with attached `srv-*` drafts present!), and hydration count per page `<= 1` (preventing O(N²) regressions!).
- `jmap_fault_recovery`: separate focused tests for `anchorNotFound` (no skipped message!), `cannotCalculateChanges` (full resync prunes deleted threads while preserving locally edited/failed `srv-*` drafts and local `draft-*`!), partial `Email/get notFound`, persisted resume across `MailEngine` restart, and mid-backfill incoming mail.
- `gmail_unlimited_sync_middle_page_drafts_and_faults`: 120+ threads across 4 pages with drafts on page 2, multi-page history delta, expired `historyId` 404 recovery, stale `pageToken` 400 recovery, HTTP 429 retry, volatile `attachmentId` refresh, and `attachment_downloads == 0` during sync.
- `media_and_cid_pipeline`: >60 remote images + table-cell images + `cid:`-only newest Inbox thread + `data:image/png;base64,...` + 1×1 no-attr tracker + 404 + corrupt/evicted cache file → verifies exact expected image hashes reach `Ready`/`Failed`/`Blocked`, `cid:` downloads ONLY on thread open (`non_inline == 0`), and `Spam`/`Trash` skip remote fetches cleanly without sticking on loading.
- `draft_send_undo_and_race_barriers`: deterministic request-barrier tests for Undo-Send cancel, Discard suppressing late save, Gmail `Sending` + late same-ID PUT (`draft_delete_calls == 0`), JMAP `Sending` + late new-ID orphan cleanup, and offline `pending_ops` retry.
- `wire_request_goldens_and_ssrf_policy`: golden JSON snapshots of emitted JMAP/Gmail request shapes + strict production SSRF unit checks.

### 5.2 Layer 3 — `crates/desktop/tests/suite.rs`
- **Exhaustive Mechanical Registries:**
  - Compile-time exhaustive `match` over every `OverlayMode` and every scrollable `PanelState` / all 13 `ListView` kinds — adding a new view or overlay fails compilation until registered in `scroll_matrix`!
- **`scroll_matrix` (Real `VisualTestContext` + `MacTextSystem` + Live Row Prepaint Bounds):**
  - Every ListView panel (seeded to overflow viewport; Mail Inbox at 1,000 rows) + Sidebar ListView:
    - Asserts `max_scroll > 0`, `-max <= offset <= 0`, selected row prepaint bounds strictly inside clip bounds after `down` × 25, `pagedown`, `end`, `up` × 15, `pageup`, `home`, `j`, `k`, `cmd-down`, `cmd-up`, and untouched panel/overlay handles remain unchanged!
    - Tests filter shrink/grow cycle `1000 → 2 → 0 → 1000` (proving `offset.y <= 0.0`, no wedged positive clamp!).
    - Tests **filter-focused vs filter-blurred** key routing (letters type in filter when focused; scroll/navigate when blurred).
    - Tests **open-then-key with NO intermediate `draw()`** (catching first-key `max_offset == 0` bootstrap bugs!).
  - Every non-ListView scrollable panel (`MailThread`, `MailDraft`, `NoteEditor`, Sidebar `MailThread`) & every scrollable overlay (`ContextInspector`, `Help`, `History`, `Launcher`, `Overview`):
    - Asserts `max_scroll > 0`, monotonic scroll movement on `down`/`j`/`pagedown`/`space`/`ctrl-d`/`end` and `up`/`k`/`pageup`/`shift-space`/`ctrl-u`/`home`, clamping cleanly to `[ -max, 0 ]`, and overlay key interception leaving background panels untouched.
  - Viewport resize & narrow-pane stress (`1440×900`, `1280×800`, `960×700` with Sidebar open).
- **`mail_e2e_desktop` (Full-Stack GPUI + Real `MailEngine` + `mail-test-support`):**
  - Drives real `SuperappShell` via `simulate_keystrokes` and `simulate_click`:
    - Sync UI lifecycle: `Signal` backfilling progress → `650 · synced` → `Error` Alert tone on fault; `blob_downloads == 0` after `wait_idle()`.
    - Auto-read / viewed state: cold boot stays unread; `down` + logical clock advance `650ms` marks read + updates footer `"Read"`→`"Unread"` + sends remote `Email/set`; quick `A→B` cancels A; `m` marks unread + stays unread across dwell & stale hydration; click marks read in 0ms; unread messages in multi-message thread stay expanded when auto-read fires!
    - Real image rendering via shared `ImageViewState` + **GPUI painted image sprite probe**: hero PNG, table-cell PNG, and inline `cid:` PNG all appear in **both** `ImageViewState::Ready` AND actual painted image sprites with nonzero clipped bounds; tracker removed (`Hidden`); 404 shows `Failed`; **exact expected image hash sets match and `Pending == 0`**!
    - Deep scroll to row 600 triggers lazy `MailLoadThread` and paints full thread body.

### 5.3 Layer 4 — Native macOS Metal Smoke, Perf Gate & Android Lane
- **`superapp-desktop --smoke-window` (macOS real Metal + CoreText window, runs the release binary):**
  - Opens a real GPUI Metal window with disabled production mail (`ShellDeps::smoke_fixture()`), loads a fixture with a `>4096px` tall PNG + 60 images + a known opaque color swatch, injects in-process macOS `NSEvent` letter shortcuts (`j`, `k`, `m`) and scroll keys (never `CGEventPost`), scrolls through the 60 images verifying decode completion & painted sprites, performs a tiny color-swatch pixel readback check to prove non-blank Metal presentation, and exits `0` in `< 3s` (prints `SKIPPED (no WindowServer)` loudly if headless).
- **`superapp-desktop --bench-overview`:**
  - Measures `shell_render_cpu_ms` (clearly labeled as shell-render CPU, aggregating `>= 60` warm frames across transitions so 60Hz displays always qualify). Advisory by default (noisy under parallel builds), hard-fail under `--perf-strict`.
- **Android JNI & Kotlin (`crates/android-jni` + `android/app/src/test/`):**
  - Rust JNI test runs `BridgeRuntime` with injected `MailEngine` + `MockJmapServer` through `CoreCommand` / `AppSnapshot` JSON (auto-read, lazy thread load, image `localPath`/`failed`, sync stats).
  - **Rust → Kotlin Strict Golden DTO Contract:** Rust test generates deterministic normalized golden `AppSnapshot` JSON covering every DTO variant (into `android/app/src/test/resources/golden_snapshots.json`, checked against drift unless `UPDATE_GOLDEN=1`). Kotlin JUnit test decodes with **strict `Json { ignoreUnknownKeys = false }`** via extracted pure `SnapshotCodec` (no `CoreBridge.loadLibrary` in JVM tests!) and verifies lossless roundtrip.
  - Pure Kotlin unit tests verify extracted cursor-to-scroll-target math (`ListViewBrick`) and image sizing math (`RichDocumentBrick`).
  - *Honest Android scope note:* `./scripts/verify.sh --full` guarantees Rust JNI + strict Kotlin DTO/codec/scroll-math parity and APK compilation; live Jetpack Compose layout & bitmap rendering requires a connected Fold 8 device/emulator (`connectedDebugAndroidTest`) whenever Android UI/layout/media code changes.

### 5.4 Layer 5 — Unified Verification Script (`scripts/verify.sh`)
- **`./scripts/verify.sh --fast`** (warm-cache target `< 15s` on Apple Silicon; prints per-step timings):
  - **Fail-closed release feature guard:** checks BOTH `superapp-desktop` and `superapp-android-jni` normal+build `cargo tree` graphs (capturing stdout without `grep -q` SIGPIPE loopholes) to guarantee `test-harness` is absent from production builds.
  - `cargo test --workspace --locked --offline` (or `cargo nextest run` with slow-timeout when installed) + asserts every named integration suite (`superapp-core`, `superapp-mail`, `superapp-desktop`, `superapp-android-jni`) executed non-zero tests.
  - `cargo clippy --workspace --all-targets --locked --offline -- -D warnings`.
- **`./scripts/verify.sh --desktop`:** `--fast` + release `superapp-desktop` build + binary sentinel check (`SUPERAPP_TEST_HARNESS_SENTINEL` absent from `target/release/superapp-desktop`) + `--smoke-window` + `--bench-overview`.
- **`./scripts/verify.sh --android`:** `aarch64-linux-android` release `.so` build + sentinel check + copy to `jniLibs/arm64-v8a` + Gradle `:app:testDebugUnitTest :app:assembleDebug --offline --no-daemon`.
- **`./scripts/verify.sh --full`:** `--desktop` + `--android` (mandatory pre-handoff gate).
- **`./scripts/verify.sh --live`:** opt-in read-only contract check against real Fastmail/Gmail credentials from env vars (never run in default/CI offline gates).

---

## 6. Mechanical Enforcement & Mutation Self-Checks

1. **Exhaustive Registries:** `OverlayMode`, all 13 `ListView` panels, scrollable non-ListView panels, and network `Effect`s are matched exhaustively inside the test registries (compile error if omitted).
2. **Release Guard:** `scripts/verify.sh` fails if `test-harness` leaks into default/release builds.
3. **Mutation Validation (During Framework Implementation):** Temporarily break (a) keyboard scroll offset update, (b) `DocBlock::Table` image patching, (c) auto-read `MailSetFlags` emission, and (d) JMAP clamped-limit continuation — verify each mutation turns the suite **RED**, then restore and verify **GREEN**.
