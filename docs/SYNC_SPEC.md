# Superapp v2 — End-to-End Encrypted State Sync & Agents Sync Specification

> **Status**: Revision 8 — hardened and signed off; moving directly into M1 implementation.
> **Companion docs**: [DESIGN.md](file:///Users/andrey.rudenko/code/superapp/docs/DESIGN.md), [AGENTS_SPEC.md](file:///Users/andrey.rudenko/code/superapp/docs/AGENTS_SPEC.md), [MAIL_SPEC.md](file:///Users/andrey.rudenko/code/superapp/docs/MAIL_SPEC.md), [TESTING.md](file:///Users/andrey.rudenko/code/superapp/docs/TESTING.md).

---

## 1. Goals, Principles & Confirmed Decisions

Superapp v2 is a personal workspace running on **macOS Desktop (GPUI)** and **Android Galaxy Fold 8 (Jetpack Compose)** over a unified local SQLite database (`superapp.db`). State sync keeps user-authored application state — starting with **Agents** and **app preferences**, and designed as a reusable declarative substrate for future apps (Notes, Tasks, Contacts, RSS, Fluent, KB) — synchronized across devices.

### Confirmed Architectural Decisions
1. **Always-Writable Local-First SQLite (Zero Leases / Zero Locks)**:
   - Every device owns its local `superapp.db` and writes immediately offline or online without waiting on another device.
   - Workspace layout (Loci, panels, sidebar state, scroll positions) and external provider caches (Mail threads/messages/attachments/drafts synced via JMAP/Gmail) stay strictly **device-local**.
2. **Zero-Knowledge E2EE Store-and-Forward Relay on Cloudflare Workers + SQLite Durable Objects**:
   - Replaces v1's direct-P2P `iroh` requirement (which required both devices to be online simultaneously and carried heavy Android JNI/Doze/relay friction).
   - A minimal Cloudflare Worker routes each sync account to one **SQLite-backed Durable Object** (`AccountSyncDO`) storing an append-only sequence of **opaque, client-encrypted, compressed binary change batches**.
   - Delivers **instant live sync** via WebSocket Hibernation when both devices are open, **async offline catch-up** when the MacBook sleeps and the Fold 8 wakes later, and **encrypted cloud restore** for new/wiped devices. *(Note: Cloudflare DO 30-day Point-in-Time Recovery is a manual Wrangler disaster-recovery mechanism, not an automatic backup; §4.3 enforces continuity checks so a DO restore/reset can never silently lose or skip batches.)*
   - Client sync logic talks through a clean `SyncTransport` trait so tests run deterministically in memory and self-hosted relays implementing the same binary HTTP/WS contract are drop-in compatible.
3. **Atomic Transaction Batches + Declarative Replication Policies**:
   - Each local `SyncTx` transaction emits one atomic batch (or one multi-part `group_id` applied atomically when all parts arrive), applied inside one `BEGIN IMMEDIATE` transaction with `PRAGMA defer_foreign_keys = ON` and guaranteed `ROLLBACK` on error.
   - Apps declare table policies in `AppRegistry` (`TableSchemaDoc`): **`AppendOnly`** (immutable whole-row insert via `ON CONFLICT(pk) DO NOTHING`, with safe schema-upgrade extension column fill) or **`LwwColumns`** (per-column `(hlc, writer_origin)` Last-Writer-Wins + explicit soft-delete tombstones).
4. **Clean UUIDv7 `TEXT` Primary Keys for `agent_*` Tables**:
   - Losslessly migrates `agent_chats`, `agent_runs`, `agent_turns`, `agent_calls`, and `agent_turn_contexts` from `INTEGER PRIMARY KEY AUTOINCREMENT` to strictly monotonic **UUIDv7 `TEXT` primary keys** once at process startup (`app_migrations('agents')` v2 → v3).
5. **Single-Owner-Per-Run + Origin-Scoped Approvals (`Allow` Origin-Only; Remote Preview + `Refuse`)**:
   - Only a run's `origin_device_id` writes run lifecycle/usage, call status/output, and turns for that `run_id`.
   - Non-origin devices display full synced `approval_meta_json` previews as *"Waiting on \<Device\>"*, disable `Allow`, and send sticky monotone **`Refuse` / `Stop` request signals** enforced durably inside every origin admission CAS and startup scan — or start a **brand-new run** via explicit *"Continue Here"* (with a clear unsynced-side-effects warning).

### Explicitly Out of Scope (Sync v1)
- Destructive local GC / hard-purging of soft-deleted tombstoned chats (soft-deleted rows stay hidden behind the unbypassable `TEMP VIEW` privacy boundary so long-offline resurrection never diverges; irreversible purge belongs to M5 coordinated compaction / Key Rotation).
- Ephemeral live token `StreamDelta` WebSocket fan-out (turns/tool steps sync at commit boundaries; live streaming fan-out is a Phase 2 addition).
- Remote `Allow` execution forwarding to the origin device.
- E2EE syncing of third-party credentials (`anthropic_api_key`, Fastmail/Gmail OAuth tokens — all stay strictly in local Keychain / Android Keystore).
- Binary attachment/blob replication via R2.
- Multi-user shared workspaces or character-level collaborative text CRDTs.

---

## 2. Workspace & Crate Layout

```text
workers/sync-relay/     Cloudflare Worker + SQLite Durable Object (`AccountSyncDO`):
                        self-authenticating account routing, optional deployment gate token,
                        separate HKDF admin-delete capability, binary-framed idempotent push
                        & paginated pull, continuity check (409), immutable keycheck sentinel,
                        chunked snapshot tables, WebSocket Hibernation with zero-billing
                        ping/pong auto-response, Vitest + Miniflare suite.

crates/core/            Pure, deterministic, zero-I/O Rust:
                        - `sync_model.rs`: SyncStatus, SyncDeviceRecord, SyncHydration, JoinPreview
                        - `registry.rs`: `SyncTablePolicy` on `TableSchemaDoc`, updated v3 `AGENTS_TABLES`,
                          `SYNC_TABLES` (`sync_devices`, `app_prefs`, internal hidden `sync_*`)
                        - `effects.rs`: opaque handle-only `Effect::Sync*` (ZERO secret bytes in Effect!)
                        - `agent_model.rs`, `ui.rs`, `apps/agents.rs`, `state/mod.rs`, `state/agent_ops.rs`:
                          UUIDv7 `String` IDs, origin/remote-signal badges, local-only/deleted chat UX
                        - `apps/system.rs`: `system.sync` panel over existing semantic bricks

crates/storage/         Unified `superapp.db` substrate:
                        - Startup migration barrier (OS advisory lock + v2->v3 agents migration)
                        - `sync_meta.rs`: account-scoped `sync_*` & `app_prefs` DDL, HLC, `SyncTx`
                          outbox capture, atomic batch/group applier, `verify_sync_schema_parity`
                        - `query.rs`: per-connection 128-bit CSPRNG inner `TEMP VIEW` + SQLite
                          authorizer blocking all CTE/direct `main.agent_*` bypasses, `temp.sqlite_*`
                          metadata discovery, and internal `sync_*` tables on `open_ro`

crates/sync/            Platform-agnostic sync runtime (one engine per DB via advisory lock):
                        - `crypto.rs`: pairing token, HKDF-SHA256 subkeys (auth, enc, admin-delete, fp),
                          XChaCha20-Poly1305 AEAD, keycheck sentinel, `zeroize`
                        - `protocol.rs`: versioned JSON + `flate2` framing + decompression caps,
                          binary HTTP push/pull wire codec
                        - `transport.rs`: `SyncTransport` trait, `HttpWsTransport` (`reqwest` +
                          `tokio-tungstenite` over `rustls-tls-webpki-roots`), `InMemoryTransport`
                        - `credentials.rs`: `SyncCredentialStore` (`GetSecretResult`, durable set/delete,
                          read-back verify, macOS Keychain, Android JNI callback, memory)
                        - `engine.rs`: `SyncEngine` Tokio worker (epoch-fenced session lifecycle,
                          resumable bounded backfill, pull->push loop, WS Hibernation client,
                          409 continuity recovery, post-apply FTS flag + hydration hooks)

crates/agents/          Agents engine upgraded for sync:
                        - Lossless v2->v3 UUIDv7 startup migration + `origin_device_id` + `deleted_ms`
                        - All replicated writes via `SyncTx` with bounded `SQLITE_BUSY` retry
                        - Single-owner-per-run invariants + durable Stop/Refuse admission CAS &
                          startup level-triggered reconciliation + `Continue Here`
                        - Run-grouped turn ordering + active-run/mixed-server-tool safe normalization
                          + per-turn `thinking_invalid_up_to_hlc` watermark
                        - Origin-scoped `sweep_interrupted_runs(this_device_id)` + resumable FTS worker
                        - `notify_external_db_change()` reconciling live waiters, cancellations,
                          `cached_default_model`, and UI hydration

crates/desktop/         Mounts `SyncEngine` (`shell/sync_host.rs`, pure `smol::channel` wakeups),
                        moves draft upsert off GPUI main thread (preserving ordering before
                        `CoreActionReply`), implements macOS `.currentHostOnly` + `ConcealedType` +
                        `TransientType` 60s auto-clearing clipboard, renders `system.sync`.

crates/android-jni/ +   Mounts identical `SyncEngine` over durable `AndroidCredentialBridge`
android/                (`Boolean` commit propagation + typed `KeyInvalidated` errors +
                        `dataExtractionRules`), moves `MailDb::open`+`upsert_draft` off main thread
                        in `android-jni/src/lib.rs:339` (preserving ordering before `CoreActionReply`),
                        `EXTRA_IS_SENSITIVE` 60s clipboard, String UUIDv7 DTOs (`CoreBridge.kt`,
                        `SnapshotCodec.kt`, `AgentBricks.kt`, `golden_snapshots.json`), `onResume` kick.
```

### Pure-Rust Dependency Hygiene (Android NDK Parity)
Zero C cross-compilation dependencies added for `aarch64-linux-android`:
- Already in `Cargo.lock`: `hkdf`, `sha2`, `flate2` (pure-Rust `miniz_oxide`), `uuid` (enable `v7`), `base64`, `getrandom`, `zeroize`, `rustls`, `reqwest`.
- Additions: `chacha20poly1305` (pure RustCrypto), `tokio-tungstenite` (`rustls-tls-webpki-roots`).

---

## 3. Cryptography, Authentication, Secret Hygiene & Device Identity

### 3.1 Key Hierarchy (Strict Domain Separation)
A single 32-byte CSPRNG `master_key` is generated on account creation and stored strictly in the OS secret store (`zeroize::Zeroizing` in memory):
- **macOS**: Keychain service `dev.superapp.v2.sync`. In signed builds with Data Protection Keychain entitlement, uses `kSecUseDataProtectionKeychain = true` + `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`; in unsigned local dev builds falling back to the legacy login Keychain (where `ThisDeviceOnly` is ignored), hardware `install_fp` (§3.5) and `origin_seq` conflict detection still catch Migration Assistant clones reliably. Keys: `master_key`, `relay_access_token` (optional), `device_id`.
- **Android**: `AndroidCredentialBridge` (hardware-backed AndroidKeyStore AES-256-GCM) under keys `sync:master_key`, `sync:relay_access_token`, `sync:device_id`, paired with `android:dataExtractionRules="@xml/data_extraction_rules"` excluding `superapp.db*` and `superapp_mail_keystore_v1` from cloud backup AND device-to-device (D2D) transfer (`targetSdk 36`).
- **Durable Persistence & Read-Back Law (P0)**:
  - `AndroidCredentialBridge.setSecret` and `deleteSecret` MUST return `Boolean` reflecting `prefs.edit()...commit()` (catching Keystore/I/O exceptions and returning `false`), and JNI (`crates/android-jni/src/lib.rs`) MUST propagate `Result<(), String>` instead of returning `Ok(())` for a void method!
  - `SyncCredentialStore::get_secret` returns a typed `GetSecretResult { Found(Zeroizing<String>), NotFound, KeyInvalidated(String), Error(String) }` — never silently conflating `AEADBadTagException` / `KeyPermanentlyInvalidatedException` with `NotFound`!
  - Before activating a newly created or joined `master_key` or uploading a single batch, `SyncEngine` persists `master_key` and `device_id`, reads both back from `SyncCredentialStore`, and verifies byte-for-byte equality; failure aborts activation cleanly with an actionable error.

All derived subkeys use `HKDF-SHA256` with salt `"superapp-sync-v1"` and distinct `info` labels:

| Derived Value | Derivation | Visibility | Purpose |
|---|---|---|---|
| `auth_token` | `base64url(HKDF(master_key, "relay-auth")[0..32])` | Sent to Relay (`Authorization: Bearer`) | Authenticates push/pull/WS/keycheck GET |
| `admin_token` | `base64url(HKDF(master_key, "relay-admin-delete")[0..32])` | Sent ONLY on account creation & `DELETE` (`X-Superapp-Admin-Token`) | Separate capability for destructive account wipe & initial keycheck pin |
| `account_id` | `hex(SHA-256("superapp-do-v1:" \|\| auth_token)[0..16])` | Sent in URL path (32 hex chars) | Deterministic Durable Object name; self-bound to `auth_token` |
| `enc_key` | `HKDF(master_key, "batch-aead-xchacha20poly1305")[0..32]` | **Client-only (never leaves device)** | Encrypts/decrypts batches, keycheck, and snapshots |
| `account_fp` | `hex(SHA-256("superapp-fp-v1:" \|\| enc_key)[0..4])` | UI display (`a1b2-c3d4`) | Human-verifiable Join preview fingerprint |

### 3.2 Relay Authentication, Separate Admin Capability & Pinned Key-Check Sentinel
1. **Self-Authenticating Account Binding**: On every `/v1/accounts/:account_id/*` request and WS upgrade, the Worker checks `Authorization: Bearer <auth_token>`, computes `expected = hex(SHA-256("superapp-do-v1:" || auth_token)[0..16])`, and compares via `crypto.subtle.timingSafeEqual`.
2. **Optional Deployment Gate (`RELAY_ACCESS_TOKEN`)**: When Wrangler secret `RELAY_ACCESS_TOKEN` is configured, every `/v1/accounts/*` request must include `X-Superapp-Relay-Token` (constant-time verified) before routing to any DO. Tokens travel only in HTTP headers, never URL query strings.
3. **Immutable Key-Check Sentinel + Local Pinning (`GET/PUT /v1/accounts/:id/keycheck`)**:
   - On account creation, the client uploads an immutable AEAD-encrypted sentinel JSON (`{ "v": 1, "magic": "superapp-keycheck-v1", "clock_rebase": bool, "rebase_baseline_count": u64, "rebase_baseline_sha256": "<hex>" }`, encrypted with `enc_key`, `AAD = "superapp-sync-v1\0\x01\0" || account_id || "\0keycheck"`) via `PUT /keycheck` with `X-Superapp-Admin-Token: <admin_token>`, storing both the sentinel AND `SHA-256(admin_token)` into `meta` (`INSERT OR IGNORE`, immutable once set!). Because `clock_rebase` and its baseline commitment live strictly inside the `enc_key`-authenticated ciphertext, a compromised relay can NEVER forge a rebase!
   - `DELETE /v1/accounts/:id` requires BOTH valid `Authorization: Bearer <auth_token>` AND `X-Superapp-Admin-Token` matching the stored `admin_token_sha256` (preventing an actor who only captured `auth_token` from wiping the DO or replacing `keycheck`!).
   - Clients pin `sync_self.keycheck_sha256` locally on first verified sync. If AEAD decryption fails on a pulled batch:
     - Fetch `GET /keycheck`: if its SHA-256 differs from pinned `keycheck_sha256` → **`SyncConnectionState::RelayKeycheckTampered`** (high-severity security alert, pause without advancing cursor!).
     - If unpinned (brand-new join) and sentinel fails decryption → **`SyncConnectionState::WrongSyncKey`** (pause without advancing cursor!).
     - If sentinel matches pin & decrypts cleanly → our key is right and that single batch is corrupt/tampered! Quarantine ONLY that batch into `sync_quarantine` (preserving raw ciphertext), alert the user, and continue syncing subsequent batches.

### 3.3 Batch Encryption Envelope (AEAD + Versioned AAD)
Every `SyncBatch` is serialized as compact UTF-8 JSON, compressed with raw deflate (`flate2`, level 6), and encrypted with **XChaCha20-Poly1305** using a fresh 24-byte CSPRNG nonce:

```text
Wire payload bytes:
  [0]       envelope_version: u8 = 1
  [1..25]   nonce: [u8; 24]
  [25..]    ciphertext || 16-byte Poly1305 tag
```

**Associated Authenticated Data (AAD)**:
```text
"superapp-sync-v1\0" || [envelope_version: u8] || "\0" || account_id || "\0" || batch_id || "\0" || origin_device_id
```
After decrypting and parsing `SyncBatch`, the client MUST assert `batch.batch_id == wire_batch_id && batch.origin == wire_origin` (quarantining on mismatch).

**Consistent Size & Decompression Caps**:
- Pre-commit domain bounds: user message text ≤ **256 KiB**, frozen context pill ≤ **32 KiB**, synced `agent_calls.output_json` ≤ **256 KiB** (with explicit truncation marker).
- Max single `SyncOp`: **384 KiB uncompressed**, **256 KiB compressed** (enforced pre-commit in `SyncTx`).
- Max single `SyncBatch` wire payload: **512 KiB ciphertext**; max decompressed JSON per batch: **2 MiB** (max **4 MiB** total across a multi-part transaction group). Enforced via `Read::take(MAX_DECOMPRESSED_BYTES + 1)` *before* `serde_json::from_slice`.
- Max aggregate HTTP `push` / `pull` binary body: **2 MiB** (`2_097_152` bytes, max 16 batches per `push`, enforced before buffering in Worker!). Every multi-part transaction group (`part_count <= 8`) MUST fit inside **one** atomic `POST /push` request (`ctx.storage.transactionSync()`) — `SyncTx` caps each part's compressed payload at **≤ 250 KiB** AND verifies the exact encoded push wire size BEFORE commit:
  `exact_push_wire_bytes = 19 + sum_i(20 + 41 + compressed_len_i) <= 2_097_152`
  (accounting for the 19-byte request header, 20-byte per-batch framing, and 41-byte AEAD version+nonce+tag envelope so an accepted local group can NEVER trigger HTTP `413`!).

### 3.4 Pairing Token, Secret Redaction & Clipboard Hardening (P0)
- **URL Enforcement**: Strictly **`https://`** (allowing `http://127.0.0.1` / `http://localhost` ONLY under `#[cfg(any(debug_assertions, feature = "test-harness"))]`).
- **Pairing Token**: `superapp-sync-v1:<base64url(JSON)>` encoding `{ "v": 1, "url": "https://...", "k": "<base64url-32B-master_key>", "r": "<optional-relay-access-token>" }`.
- **Zero-Secret-In-`Effect` Law**:
  - `Effect::SyncCopyPairingToken`, `Effect::SyncPreviewPairingToken { handle }`, and `Effect::SyncCreateAccount { relay_url, relay_token_handle }` **NEVER carry raw secret bytes** (preventing leakage via `#[derive(Debug, Serialize)]`, `EffectLog`, `EffectRecord`, JNI snapshot DTOs, and `system.effects_recent`).
  - Form secret inputs move directly into a host-owned `Zeroizing` one-shot secret slot returning an opaque `SecretHandle(u64)` (wiped on consume or panel close).
  - `Effect::SyncCopyPairingToken` reads credentials directly from `SyncCredentialStore` in the host shell, formats the token into `Zeroizing<String>`, and writes to the clipboard with OS-hardened privacy:
    - **macOS**: Call `NSPasteboard.generalPasteboard.prepareForNewContents(with: .currentHostOnly)` (macOS 12+, genuinely blocks Universal Clipboard / Handoff!) AND attach `org.nspasteboard.ConcealedType` + `org.nspasteboard.TransientType` (blocks clipboard history managers), plus **60-second conditional auto-clear** (clears only if clipboard SHA-256 still matches!).
    - **Android**: Set `ClipDescription.EXTRA_IS_SENSITIVE = true` (blocks Samsung Keyboard / Gboard clipboard history on Fold 8 API 36), plus **60-second conditional auto-clear**.
  - Sensitive sync effects (`system.sync.copy_token`, `system.sync.configure`) are excluded from the `system.effects_recent` agent tool.

### 3.5 Per-Device Identity, Restore Safety & Exact Clone Detection (P0/P1)
- Each device generates a unique `device_id` (32 lowercase hex chars from 16 CSPRNG bytes) on first boot, stored in `sync_self.device_id` and mirrored in Keychain/Keystore alongside a hashed hardware/install fingerprint (`sync_self.install_fp`: `SHA-256("superapp-hw-v1:" || IOPlatformUUID)` on macOS; `SHA-256("superapp-hw-v1:" || Settings.Secure.ANDROID_ID)` on Android) and `sync_self.previous_device_ids_json` (JSON array of retired local IDs).
- Every local batch embeds a strictly monotonic **`origin_seq: i64`** inside the encrypted `SyncBatch` (`sync_self.local_origin_seq += 1` inside the commit txn) AND records `(account_id, batch_id, origin, origin_seq, canonical_sha256)` in `sync_local_receipts` inside the **same transaction**, where `canonical_sha256 = SHA-256(payload_compressed)` (computed over the compressed plaintext bytes — NOT wire ciphertext, because wire nonces are random!).
- **Handling ALL Restore & Clone Scenarios (Zero False Rotations)**:
  1. **Always AEAD-decrypt first**, verify `batch.batch_id == wire_batch_id && batch.origin == wire_origin`, then compute `canonical_sha256 = SHA-256(decrypted_payload_compressed)`.
  2. **Proven local echo**: If `(current_account_id, batch_id)` exists in `sync_local_receipts` with matching `canonical_sha256` → already committed locally; advance cursors without SQL re-apply.
  3. **Same-device restore OR `409` / same-account reconnect**: If `batch.origin == this_device_id`, `(current_account_id, batch_id)` is NOT in `sync_local_receipts`, AND **no conflicting receipt** exists for `(current_account_id, origin = this_device_id, origin_seq = batch.origin_seq)` → **NOT a clone!** Apply our own batch idempotently, insert its receipt into `sync_local_receipts`, and advance `local_origin_seq = max(local_origin_seq, batch.origin_seq)`. *(Missing receipt alone NEVER triggers clone rotation!)*
  4. **Genuine Clone Detection**:
     - **Startup hardware/keystore check**: If `current_install_fp != sync_self.install_fp` (e.g., Migration Assistant onto a new Mac) OR Android returns `GetSecretResult::KeyInvalidated` (Android D2D transfer lost Keystore key) → **ONLY the copy whose hardware/keystore changed** rotates `device_id`!
     - **Runtime fork proof**: During pull, if `batch.origin == this_device_id` AND `sync_local_receipts` ALREADY holds a **different `batch_id`** for the exact same `(current_account_id, this_device_id, batch.origin_seq)` → indisputable fork! Deterministic single-side rotation: rotate if `our_conflicting_batch_id > remote_batch_id` (so two clones with identical hardware don't both thrash!).
     - **Safe Rotation Procedure**:
       1. Persist + read-back verify a fresh `device_id` in Keychain/Keystore; append old `device_id` to `sync_self.previous_device_ids_json`; update `sync_self.device_id` and `install_fp`; reset `local_origin_seq = 0`.
       2. Re-stamp all pending `sync_outbox` rows for `current_account_id`: assign fresh `batch_id`, new `origin = new_device_id`, fresh sequential `origin_seq` (preserving every cell's original `(hlc, writer_origin)` inside `SetCols`!), and update matching `sync_local_receipts` rows so push never fails `origin == device_id`!
       3. For any local non-terminal `agent_runs` still owned by the retired `old_device_id`: abort local in-memory workers (`run_cancels`) ONLY — do **NOT** emit a synced `cancel_requested_hlc` (because in a Migration Assistant clone, `old_device_id` is still the source Mac's live identity!); leave taking over any orphaned run on this machine to explicit `"Continue Here"`.

### 3.6 Key Rotation (Honest Device Removal & Clock-Exhaustion Rebase)
All paired devices share `master_key`, so `sync_devices.hidden` is strictly a UI roster filter and cannot evict a lost device. `system.sync` provides **`Rotate Sync Key`**:
1. Generates a brand-new `master_key` (new `account_id` / DO / `admin_token`), verifies Keychain/Keystore read-back.
2. Transitions session (`sync_epoch + 1`), uploads `keycheck` (with new `admin_token`) and runs resumable backfill of all synced local data (preserving original per-cell `(hlc, writer_origin)` during ordinary rotation).
3. Optionally sends `DELETE /v1/accounts/:old_account_id` (authenticated with old `auth_token` + old `X-Superapp-Admin-Token`) to retire the old DO (`410 account_retired`).
4. Remaining trusted devices re-pair with the new pairing token.
- **Exceptional `Rotate & Rebase Clocks` (`SyncError::ClockExhausted`)**: If a cell or chat ever hits `MAX_VALID_HLC` (§5.3), ordinary rotation alone would preserve exhausted HLCs. `Rotate & Rebase Clocks` creates a brand-new `account_id` / DO where rebase authority is authenticated strictly inside the AEAD-encrypted `keycheck` sentinel (§3.2, NEVER via an unauthenticated HTTP header!):
  1. **Initiator**: atomically rebases ALL local `sync_col_hlc`, `agent_runs.created_hlc`, `agent_turns.created_hlc`, and `agent_chat_local_state.thinking_invalid_up_to_hlc` (strictly preserving relative sort order!) onto fresh monotonic current-time HLCs seeded from `now_ms << 16` under `this_device_id`, resets `sync_self.last_hlc` to the new max, uploads the complete rebased baseline batches to the brand-new DO FIRST, computes `rebase_baseline_count` and `rebase_baseline_sha256 = SHA-256(concat(sorted baseline batch_ids || canonical_sha256))`, seals `{ clock_rebase: true, rebase_baseline_count, rebase_baseline_sha256 }` into the immutable `enc_key`-encrypted `PUT /keycheck` sentinel, and retires the old DO (`410 account_retired`).
  2. **Returning Peers (Authenticated Rebase-Generation Join Protocol)**: When a peer joins a new account whose **AEAD-decrypted `keycheck` sentinel** asserts `clock_rebase == true` (verified with `enc_key`!): (a) pulls all batches from `0` into local staging first and **verifies baseline completeness** (`count >= rebase_baseline_count` and `SHA-256` over the first `rebase_baseline_count` verified batches matches `rebase_baseline_sha256` — aborting cleanly without mutating local state if incomplete or mismatched!), (b) inside one atomic transaction, **durably preserves** any local unsynced edits/chats into a persisted `sync_rebase_buffer` table (denied on `open_ro`) before touching clocks, clears local `sync_col_hlc`, adopts the verified authoritative rebased baseline in rebase-apply mode (updating existing rows including `agent_turns.created_hlc`), **atomically recomputes every chat's local-only `agent_chat_local_state.thinking_invalid_up_to_hlc` from the verified rebased turn HLCs AND resets `sync_self.last_hlc` to the max verified baseline HLC**, and (c) only then imports user-approved `sync_rebase_buffer` edits under freshly re-minted current-time HLCs — NEVER uploading pre-rebase `MAX_VALID_HLC` clocks!

---

## 4. Cloudflare Worker & SQLite Durable Object (`workers/sync-relay/`)

### 4.1 Durable Object SQLite Schema (`AccountSyncDO`)
Configured in `wrangler.toml` with `new_sqlite_classes = ["AccountSyncDO"]`:

```sql
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value BLOB NOT NULL                 -- 'keycheck', 'admin_token_sha256', 'min_retained_seq'
);

CREATE TABLE IF NOT EXISTS batches (
  server_seq INTEGER PRIMARY KEY AUTOINCREMENT,
  batch_id   TEXT NOT NULL UNIQUE,    -- client UUIDv7 idempotency key
  origin     TEXT NOT NULL,           -- transport sender device_id (32 hex chars)
  created_ms INTEGER NOT NULL,        -- relay receipt timestamp (Unix ms)
  payload    BLOB NOT NULL            -- E2EE envelope (<= 512 KiB)
);
CREATE INDEX IF NOT EXISTS idx_batches_origin ON batches(origin, server_seq);

-- Chunked snapshot storage (M5 compaction; chunks <= 1 MiB stay well below CF's 8 MB BLOB cap!)
CREATE TABLE IF NOT EXISTS snapshot_manifests (
  id          INTEGER PRIMARY KEY CHECK (id = 1),
  snapshot_id TEXT NOT NULL,
  covers_seq  INTEGER NOT NULL,
  chunk_count INTEGER NOT NULL,
  total_bytes INTEGER NOT NULL,
  created_ms  INTEGER NOT NULL,
  meta_aad    BLOB NOT NULL
);

CREATE TABLE IF NOT EXISTS snapshot_chunks (
  snapshot_id TEXT NOT NULL,
  chunk_index INTEGER NOT NULL,
  payload     BLOB NOT NULL,
  PRIMARY KEY (snapshot_id, chunk_index)
);
```

### 4.2 Binary-Framed HTTP & WebSocket Protocol (v1)
Compact binary framing (`application/octet-stream`) avoids base64's 33% bloat and large JSON parsing inside Cloudflare's 128 MB Worker memory limit and 10 ms Free CPU budget:

| Endpoint | Contract & Limits |
|---|---|
| `GET /v1/health` | Unauthenticated liveness check (`200 { "ok": true, "v": 1 }`). |
| `GET /v1/accounts/:id/keycheck` / `PUT /v1/accounts/:id/keycheck` | `GET` returns `404` if empty or `200` raw sentinel bytes. `PUT` requires `X-Superapp-Admin-Token`, idempotently stores sentinel + `SHA-256(admin_token)` (`INSERT OR IGNORE`, ≤ 256 bytes); returns `409` if already initialized with a different `admin_token_sha256`! |
| `POST /v1/accounts/:id/push` | Binary request body **≤ 2 MiB aggregate** (enforced before buffering!): `[1B ver=1][16B device_id_raw][2B count (1..=16)]` + repeated `[16B batch_id_raw][4B payload_len (<= 512 KiB)][payload bytes]`. Inside `ctx.storage.transactionSync()`: enforces caps & DO storage quota (`507` if at hard cap), idempotently inserts each batch (`batch_id` duplicate returns existing `server_seq`!). Returns JSON `{ "acked": [{ "batch_id", "server_seq" }], "head_seq": N, "approx_storage_bytes": B, "high_water": bool }`. Broadcasts `{ "type": "head", "head_seq": N, "origin": device_id }` to all other hibernated WebSockets. |
| `GET /v1/accounts/:id/pull` | Query: `?since=<seq>&since_batch_id=<uuid-or-empty>&limit=<1..64>&max_bytes=<cap<=2MiB>`. **No `exclude_origin` payload stripping**. Runs **Continuity Check (§4.3)** (`409` on mismatch) and **Retention Check** (`410` if `since < min_retained_seq - 1`). Reads `batches WHERE server_seq > since ORDER BY server_seq ASC`, **always returning at least 1 batch** if `since < head_seq` and stopping before exceeding `limit` or `max_bytes`. Returns binary frame `[4B hdr_len][hdr JSON { next_cursor, next_batch_id, head_seq, has_more, min_retained_seq, approx_storage_bytes, high_water }]` + repeated `[8B server_seq][16B batch_id_raw][16B origin_raw][4B payload_len][payload bytes]`. |
| `DELETE /v1/accounts/:id` | Requires BOTH valid `Authorization: Bearer <auth_token>` AND `X-Superapp-Admin-Token` matching `meta['admin_token_sha256']`. Wipes `batches` and `snapshot_*`, **retains `meta['admin_token_sha256']` & `meta['keycheck']`, and writes a permanent tombstone `meta['retired_ms'] = now`**. Once `retired_ms` is present, EVERY endpoint (`push`, `pull`, `ws`, `PUT /keycheck`) returns **`410 Gone` (`{ "error": "account_retired" }`)**, preventing un-rotated devices from resurrecting or re-announcing history into a compromised/wiped DO! |
| `GET /v1/accounts/:id/ws` | WebSocket upgrade via **DO Hibernation API** (`ctx.acceptWebSocket(server)`, `ws.serializeAttachment({ deviceId })`), with `ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"))` ($0 wake billing on keepalives). On `{ "type": "hello", "device_id", "since", "since_batch_id" }`: closes any stale existing sockets with the same `deviceId` (`ws.close(1000, "superseded")`), checks continuity (sending `{ "type": "reset_required", "head_seq" }` on mismatch), else sends `{ "type": "head", "head_seq" }`. Implements `webSocketClose` and `webSocketError` cleanly. |

### 4.3 Log Rollback / PITR Continuity & Capacity Policy
- **Continuity Check (`409 Conflict`) & Distinct `410 Gone` Error Codes**:
  - Client persists `applied_server_seq`, `received_server_seq`, `last_server_batch_id`, and `log_gen` (scoped to `account_id`).
  - `410 Gone` carries an explicit machine-readable `error` code that clients MUST branch on:
    - `{ "error": "account_retired" }`: DO has `meta['retired_ms']` set from Key Rotation `DELETE`. Client immediately pauses in `SyncConnectionState::AccountRetired`, prompts for the new pairing token (offering to upload/re-stamp any remaining local edits into the rotated account), and **NEVER re-announces or attempts snapshot recovery**!
    - `{ "error": "snapshot_required", "snapshot_seq": S }` (M5 retention pruning only): triggers chunked snapshot recovery.
  - On `pull(since, since_batch_id)`: if `since > head_seq`, OR (`since > 0 && since >= min_retained_seq && batches[since].batch_id != since_batch_id`), DO returns **`409 Conflict` (`{ "error": "cursor_diverged", "head_seq": H }`)**.
  - On `409`: client MUST first re-verify `GET /keycheck` against its local pinned `keycheck_sha256` (if `404` or mismatched → pause in `RelayKeycheckTampered`, **never upload!**). If pinned keycheck matches, client increments `sync_self.log_gen += 1` **WITHOUT clearing `sync_local_receipts`**, resets `received_server_seq = 0`, `applied_server_seq = 0`, `last_server_batch_id = ''`, pulls from `0` (recording every `(tbl, row_id, col)` / `AppendOnly` `(tbl, row_id)` already present on the relay), and re-announces ONLY rows/cells missing or newer locally (preserving original `(hlc, writer_origin)` and preventing N-fold storage amplification across peers!).
- **Cloudflare Storage Quota & Pruning Gate**:
  - Cloudflare DO SQLite caps storage at **1 GB (Free)** / **10 GB (Paid)** and **8 MB per SQLite BLOB/row**.
  - Relay compares `ctx.storage.sql.databaseSize` against `DO_STORAGE_QUOTA_BYTES`, sets `high_water = true` above 70%, and rejects pushes with **`507 Insufficient Storage`** above 95% (client pauses push with an alert and preserves outbox rows).
  - Relay NEVER prunes batches until a verified complete chunked snapshot (`snapshot_manifests` + `snapshot_chunks`) exists AND clients implement **`410 Gone` → chunked snapshot download + merge + local outbox replay** (M5).

---

## 5. Local Sync Engine, HLC & Conflict Resolution (`crates/storage` + `crates/sync`)

### 5.1 Declarative Sync Policy in `AppRegistry`
`TableSchemaDoc` in [crates/core/src/registry.rs](file:///Users/andrey.rudenko/code/superapp/crates/core/src/registry.rs) gains `pub sync: SyncTablePolicy`:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncTablePolicy {
    /// Device-local only (Mail caches, FTS5 indexes, local bookkeeping).
    LocalOnly,
    /// Immutable row written once; inserted via `INSERT ... ON CONFLICT(pk) DO NOTHING`.
    /// Deferred extension columns added in a later schema version fill via targeted `UPDATE`.
    AppendOnly {
        pk: &'static str,
        columns: &'static [&'static str],
    },
    /// Mutable row; each listed column merges independently by `(hlc, writer_origin)` LWW.
    LwwColumns {
        pk: &'static str,
        columns: &'static [&'static str],
        /// Structural columns required before an initial INSERT can materialize a new row
        /// (e.g. `&["created_ms"]` for `agent_chats`, `&["chat_id"]` for `agent_runs`).
        required_for_insert: &'static [&'static str],
        /// Optional soft-delete timestamp column (e.g. `Some("deleted_ms")`).
        soft_delete_col: Option<&'static str>,
    },
}
```

`verify_schema_parity` verifies for every replicated table:
1. Single `TEXT` primary key (never `INTEGER AUTOINCREMENT`).
2. Every listed column exists in `PRAGMA table_info`.
3. Every non-PK column in the table either accepts `NULL` or defines a SQL `DEFAULT`.

### 5.2 Account-Namespaced Local Sync Tables in `superapp.db`
Managed under `app_migrations('sync') = 1` (all `sync_*` tables except `sync_devices` have `hidden_from_agent = true` AND are unconditionally denied in `query.rs`'s SQLite authorizer!):

```sql
CREATE TABLE IF NOT EXISTS sync_self (
  id                       INTEGER PRIMARY KEY CHECK (id = 1),
  device_id                TEXT NOT NULL,
  previous_device_ids_json TEXT NOT NULL DEFAULT '[]',
  install_fp               TEXT NOT NULL DEFAULT '',
  device_name              TEXT NOT NULL DEFAULT '',
  sync_epoch               INTEGER NOT NULL DEFAULT 1,
  log_gen                  INTEGER NOT NULL DEFAULT 1,
  local_origin_seq         INTEGER NOT NULL DEFAULT 0,
  last_hlc                 INTEGER NOT NULL DEFAULT 0,
  received_server_seq      INTEGER NOT NULL DEFAULT 0,
  applied_server_seq       INTEGER NOT NULL DEFAULT 0,
  last_server_batch_id     TEXT NOT NULL DEFAULT '',
  account_id               TEXT NOT NULL DEFAULT '',
  relay_url                TEXT NOT NULL DEFAULT '',
  keycheck_sha256          BLOB,
  last_sync_ms             INTEGER NOT NULL DEFAULT 0,
  backfill_done            INTEGER NOT NULL DEFAULT 0,
  backfill_cursor          TEXT NOT NULL DEFAULT '',
  restore_catchup_active   INTEGER NOT NULL DEFAULT 0
);

-- Replicated via LwwColumns (pk: "device_id")
CREATE TABLE IF NOT EXISTS sync_devices (
  device_id    TEXT PRIMARY KEY,
  name         TEXT NOT NULL DEFAULT '',
  platform     TEXT NOT NULL DEFAULT '',
  last_seen_ms INTEGER NOT NULL DEFAULT 0,
  hidden       INTEGER NOT NULL DEFAULT 0
);

-- Replicated via LwwColumns (pk: "key") — replaces local agent_prefs.json
CREATE TABLE IF NOT EXISTS app_prefs (
  key        TEXT PRIMARY KEY,
  value_json TEXT NOT NULL DEFAULT 'null',
  updated_ms INTEGER NOT NULL DEFAULT 0
);

-- Per-cell LWW provenance `(hlc, writer_origin)` for LwwColumns tables ONLY
CREATE TABLE IF NOT EXISTS sync_col_hlc (
  tbl           TEXT NOT NULL,
  row_id        TEXT NOT NULL,
  col           TEXT NOT NULL,
  hlc           INTEGER NOT NULL,
  writer_origin TEXT NOT NULL,
  PRIMARY KEY (tbl, row_id, col)
) WITHOUT ROWID;

-- ALL durable sync queues & receipts are strictly namespaced by `(account_id, sync_epoch)`
-- so A -> B -> A account switches never cross-replay, leak, or silently destroy unmaterialized data!

CREATE TABLE IF NOT EXISTS sync_outbox (
  seq                INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id         TEXT NOT NULL,
  sync_epoch         INTEGER NOT NULL,
  group_id           TEXT,
  batch_id           TEXT NOT NULL UNIQUE,
  origin             TEXT NOT NULL,
  origin_seq         INTEGER NOT NULL,
  created_hlc        INTEGER NOT NULL,
  payload_compressed BLOB NOT NULL,
  canonical_sha256   BLOB NOT NULL,
  attempts           INTEGER NOT NULL DEFAULT 0,
  next_retry_ms      INTEGER NOT NULL DEFAULT 0,
  last_error         TEXT
);
CREATE INDEX IF NOT EXISTS idx_sync_outbox_acct ON sync_outbox(account_id, sync_epoch, seq ASC);

CREATE TABLE IF NOT EXISTS sync_local_receipts (
  account_id       TEXT NOT NULL,
  batch_id         TEXT NOT NULL,
  origin           TEXT NOT NULL,
  origin_seq       INTEGER NOT NULL,
  canonical_sha256 BLOB NOT NULL,
  recorded_ms      INTEGER NOT NULL,
  PRIMARY KEY (account_id, batch_id)
);
CREATE INDEX IF NOT EXISTS idx_sync_receipts_origin_seq
  ON sync_local_receipts(account_id, origin, origin_seq);

CREATE TABLE IF NOT EXISTS sync_staging (
  account_id   TEXT NOT NULL,
  group_id     TEXT NOT NULL,
  part_index   INTEGER NOT NULL,
  part_count   INTEGER NOT NULL,
  server_seq   INTEGER NOT NULL,
  batch_id     TEXT NOT NULL,
  origin       TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  received_ms  INTEGER NOT NULL,
  PRIMARY KEY (account_id, group_id, part_index)
);

CREATE TABLE IF NOT EXISTS sync_pending_cells (
  account_id    TEXT NOT NULL,
  tbl           TEXT NOT NULL,
  row_id        TEXT NOT NULL,
  col           TEXT NOT NULL,
  hlc           INTEGER NOT NULL,
  writer_origin TEXT NOT NULL,
  val_json      TEXT NOT NULL,
  PRIMARY KEY (account_id, tbl, row_id, col)
) WITHOUT ROWID;

-- Preserves unknown tables & unknown columns (including AppendOnly extension cols!) for upgrade replay
CREATE TABLE IF NOT EXISTS sync_deferred_ops (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id  TEXT NOT NULL,
  sync_epoch  INTEGER NOT NULL,
  server_seq  INTEGER NOT NULL,
  batch_id    TEXT NOT NULL,
  origin      TEXT NOT NULL,
  tbl         TEXT NOT NULL,
  row_id      TEXT NOT NULL,
  op_kind     TEXT NOT NULL,          -- 'unknown_table' | 'lww_col' | 'append_col_backfill'
  op_json     TEXT NOT NULL,
  received_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sync_deferred_acct ON sync_deferred_ops(account_id, id ASC);

CREATE TABLE IF NOT EXISTS sync_quarantine (
  account_id  TEXT NOT NULL,
  log_gen     INTEGER NOT NULL,
  batch_id    TEXT NOT NULL,
  server_seq  INTEGER NOT NULL,
  origin      TEXT NOT NULL,
  ciphertext  BLOB NOT NULL,
  error       TEXT NOT NULL,
  received_ms INTEGER NOT NULL,
  PRIMARY KEY (account_id, log_gen, batch_id)
);

CREATE TABLE IF NOT EXISTS sync_local_dead_letter (
  account_id         TEXT NOT NULL,
  batch_id           TEXT NOT NULL,
  group_id           TEXT,
  created_hlc        INTEGER NOT NULL,
  payload_compressed BLOB NOT NULL,
  error              TEXT NOT NULL,
  failed_ms          INTEGER NOT NULL,
  PRIMARY KEY (account_id, batch_id)
);
```

### 5.3 Hybrid Logical Clock (HLC) & Causal Edit Winnability (P1)
- **Encoding**: Signed 64-bit integer `(wall_ms << 16) | (logical as i64)` (`wall_ms >= 1` for real writes; valid through year 6429 AD).
- **Total Deterministic Ordering**: `(hlc, writer_origin)`.
- **Global Issue (`issue_hlc(now_ms)`)**:
  - `now = now_ms.max(1)`; if `now > last.wall_ms` → `(now, 0)`; else if `last.logical < u16::MAX` → `(last.wall_ms, last.logical + 1)`; else checked `(last.wall_ms + 1, 0)`.
- **Non-Destructive Remote Observe (`observe_hlc(remote_hlc, now_ms)`)**:
  - **Aligned HLC bounds (`0 <= hlc <= MAX_VALID_HLC`)**: Define one identical ceiling `MAX_VALID_HLC = (4_102_444_800_000i64 << 16)` (year 2100) enforced on BOTH batch decode (quarantining corrupt remote HLCs `< 0` or `> MAX_VALID_HLC`) AND local pre-commit issuance (`SyncTx` checks `issued <= MAX_VALID_HLC`; if a cell or chat has reached `MAX_VALID_HLC` so `checked_add(1)` would exceed it, `SyncTx` fails closed pre-commit with `SyncError::ClockExhausted` guiding the user to **`Rotate & Rebase Clocks`** (§3.6) — NEVER emitting a batch peers would quarantine!).
  - **NEVER dead-letter for ordinary clock skew**: always apply valid remote ops deterministically using their exact `(hlc, writer_origin)`.
  - Clamp only the global `sync_self.last_hlc` jump to `min(remote_hlc, (now_ms + 300_000) << 16)` (+5 min ahead of local wall clock) so one fast-clock peer cannot globally poison timestamps on unrelated rows/chats; surface a non-blocking clock-skew notice in `system.sync` if skew exceeds 60s.
- **Causal Per-Cell, Per-Run & Per-Turn Monotonicity (Prevents Future-Winner Lockout!)**:
  - When `SyncTx` writes a local update to any `LwwColumns` cell `(tbl, row_id, col)`, it reads the current winner `existing_hlc` from `sync_col_hlc` and stamps:
    `op_hlc = max(issue_hlc(now_ms), existing_hlc.checked_add(1)?)` (enforcing `op_hlc <= MAX_VALID_HLC`, else `SyncError::ClockExhausted`).
    Even if a remote peer's clock was 1 year ahead on that cell, the user's subsequent local edit ALWAYS strictly beats the winner it observed and converges identically across all devices!
  - When creating a new `agent_runs` row in `chat_id`, `SyncTx` stamps:
    `created_hlc = max(issue_hlc(now_ms), max_existing_run_created_hlc_in_chat.checked_add(1)?)` (enforcing `<= MAX_VALID_HLC`).
  - When inserting a new `agent_turns` row in `chat_id`, `SyncTx` stamps:
    `turn.created_hlc = max(issue_hlc(now_ms), thinking_invalid_up_to_hlc.checked_add(1)?, max_turn_hlc_in_chat.checked_add(1)?)` (enforcing `<= MAX_VALID_HLC`)
    so every newly generated local turn strictly exceeds any prior local thinking watermark!

### 5.4 Write Capture (`SyncTx`), Per-Cell Provenance & Atomic Groups
- **Durability**: `AgentDb` and `SyncEngine` write connections open with **`PRAGMA synchronous = FULL; PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;`**, delivering power-loss durability for committed agent writes and outbox entries while leaving high-throughput `MailDb` at `NORMAL`.
- **Pre-Config Outbox Discipline**: When `sync_self.account_id == ""` (sync not configured), `SyncTx` updates `sync_self.last_hlc` and `sync_col_hlc` normally and **does NOT enqueue into `sync_outbox`** — preventing unbounded outbox growth on devices that never enable sync.
- **Per-Cell Provenance Separation**:
  - Wire `SyncOp::SetCols` carries `cells: Vec<{ col, val, hlc, writer_origin?: String }>` (when `writer_origin` is omitted, it equals `batch.origin`).
  - During backfill, `409` re-announcement, Key Rotation, outbox re-stamping, `sync_pending_cells`, and M5 snapshots, each cell preserves its **exact original `(hlc, writer_origin)` from `sync_col_hlc`** — separate from the authenticated transport sender `batch.origin`! Re-announcing a stale cell from a third device can NEVER promote it over an equal-HLC winner!
- **Atomic `SyncTx` & Multi-Part Groups**:
  1. Opens `rusqlite::Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)` with bounded jittered retry on `SQLITE_BUSY` (propagating errors explicitly — fixing suppressed `let _ = db...` write paths in `AgentEngine`!). Never `.await` or open a second DB connection inside `SyncTx`!
  2. Skips outbox emission if the target chat has `sync_excluded = 1` (§5.6).
  3. Enforces pre-commit field/op size caps (§3.3). If configured (`account_id != ""`):
     - If ops fit in ≤ 256 KiB compressed and ≤ 2 MiB uncompressed → emits 1 `SyncBatch` (`part_count = 1`).
     - Otherwise splits into a multi-part **atomic transaction group** (`group_id: UUIDv7`, `part_index: 0..N-1`, `part_count: N <= 8`, each part ≤ 250 KiB compressed, verified pre-commit against exact `19 + sum(20 + 41 + len) <= 2_097_152` bytes and total ≤ 4 MiB uncompressed) so every group fits inside **one** atomic `POST /push` request!
     - Inserts all parts into `sync_outbox` + `sync_local_receipts` inside the **same transaction**, incrementing `sync_self.local_origin_seq` per part.
  4. `COMMIT`s atomically, then wakes `SyncEngine`.
- **Whole-Group Local Dead-Letter**: If the relay returns a permanent 4xx (`400`/`413`/`422`) for any part of a `group_id`, `SyncEngine` moves **every remaining part of that `group_id`** atomically into `sync_local_dead_letter` (never sending half a group to strand receiver staging!) and alerts the user without wedging the FIFO outbox.
- **Single-Engine Process Guard**: `SyncEngine::start` takes an OS advisory lock on `.superapp.sync.lock` beside `superapp.db` (plus in-process path singleton guard).

### 5.5 Remote Batch Apply (Rollback-Safe Transactions, Deferred Column Fill & Replay)
When `SyncEngine` pulls an ordered batch `(server_seq, batch_id, origin, ciphertext)`:
1. **Always AEAD-decrypt first** (§3.3, §3.5), check `keycheck` sentinel on AEAD error (§3.2), decompress with 2 MiB cap, parse `SyncBatch`, assert `batch.batch_id == wire_batch_id && batch.origin == wire_origin`, and compute `canonical_sha256 = SHA-256(payload_compressed)`.
2. **Receipt / Restore / Clone Check (§3.5)**:
   - Matching receipt in `sync_local_receipts(account_id, batch_id)` → advance `received_server_seq`, `applied_server_seq`, `last_server_batch_id` in a tiny txn and continue.
   - Conflicting receipt for `(account_id, this_device_id, origin_seq)` with a different `batch_id` → genuine clone rotation (§3.5) before apply.
3. **Multi-Part Group Staging (Lossless Late-Part Recovery)**:
   - Because every group is pushed atomically in one `POST /push` (`ctx.storage.transactionSync()`), parts always sit contiguously on the relay; across paginated `pull` boundaries, if `batch.part_count > 1`, insert part into `sync_staging` (advancing `received_server_seq` + `last_server_batch_id`). Once all `0..part_count` parts arrive, apply all ops across the group inside **ONE** `BEGIN IMMEDIATE` transaction and delete staged parts on commit.
   - **Never discard or quarantine incomplete staged parts at `has_more == false` or 24h**: retain `sync_staging` rows so late-arriving parts always complete assembly automatically; if a group remains incomplete for > 24h, show a quiet non-destructive alert in `system.sync` (explicitly clearable by user action if desired).
4. **Atomic Apply Transaction**:
   - Uses `rusqlite::Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)` (automatic `ROLLBACK` on `Drop`).
   - Executes `PRAGMA defer_foreign_keys = ON;` inside the txn.
   - For each `SyncOp`:
     - **Unknown table**: save verbatim in `sync_deferred_ops(op_kind = 'unknown_table')`.
     - **`InsertRow` (`AppendOnly`)**:
       - Insert all known columns via `INSERT INTO <tbl> (<pk>, <known_cols...>) VALUES (...) ON CONFLICT(<pk>) DO NOTHING` — **NEVER `INSERT OR IGNORE`**!
       - Any unknown `(col, val)` columns on that row are saved in `sync_deferred_ops(op_kind = 'append_col_backfill', tbl, row_id, op_json)`!
     - **`SetCols` (`LwwColumns`)**:
       - Any unknown columns are saved in `sync_deferred_ops(op_kind = 'lww_col', tbl, row_id, op_json)`.
       - For known columns, compare `(cell.hlc, cell.writer_origin)` against `sync_col_hlc(tbl, row_id, col)`.
       - If row `pk` **exists**: run `UPDATE <tbl> SET col1 = ?, ... WHERE <pk> = ?` ONLY for winning columns (never triggers `INSERT` `NOT NULL` evaluation!).
       - If row `pk` **does not exist**: merge winning columns with any rows in `sync_pending_cells(account_id, tbl, row_id)`. If all `required_for_insert` columns are present, execute `INSERT INTO <tbl> (<pk>, <cols...>) VALUES (...)` and clear `sync_pending_cells`; otherwise park the winning cells in `sync_pending_cells`!
       - Upsert winning cells in `sync_col_hlc` with their exact `(cell.hlc, cell.writer_origin)`.
   - Run lightweight **O(1) post-apply local projections** inside the same txn:
     - Newly inserted `user`/`assistant` turns in live chats → insert into `agent_turns_fts`.
     - If `agent_chats` receives any remote op, auto-clear `agent_chat_sync_scope.sync_excluded = 0` so already-shared chats never stay stuck one-way!
     - On **EITHER** soft-delete (`deleted_ms` → non-NULL) **OR** resurrection (`deleted_ms` → NULL): ONLY set `agent_chat_local_state(fts_dirty = 1, fts_gen = fts_gen + 1)` in **O(1) time** (NEVER scanning or deleting unbounded `agent_turns_fts` rows inside the apply transaction!). FTS search queries `JOIN agent_chats c ON c.id = f.chat_id AND c.deleted_ms IS NULL` so deleted chats disappear from search **immediately at 0 ms** while the background resumable FTS projector cleans/rebuilds `fts_dirty = 1` chats in bounded 50-row chunks!
     - Update `agent_chat_local_state.thinking_invalid_up_to_hlc` strictly when prefix-altering remote turns arrive (§6.5).
   - Advance `sync_self.last_hlc` (globally clamped), `received_server_seq`, `applied_server_seq`, `last_server_batch_id`, `last_sync_ms`, and (for own-origin restored batches) insert receipt + advance `local_origin_seq`.
   - Call `tx.commit()`:
     - **Transient SQLite error (`SQLITE_BUSY` / `LOCKED` / `IOERR` / `FULL`)**: rolls back on drop; **NEVER quarantine** — retry with backoff without advancing cursors!
     - **Permanent constraint/FK error on `COMMIT`**: Drop `tx`, explicitly execute `ROLLBACK` if `!conn.is_autocommit()` (guaranteed WAL lock release!), then open a **brand-new transaction** to store full `(account_id, log_gen, batch_id, server_seq, origin, ciphertext, error)` in `sync_quarantine` and advance `received_server_seq` + `last_server_batch_id`, raising an alert in `system.sync`.
   - **Startup & Post-Restore Catch-Up Sweep Barrier (`restore_catchup_active`)**:
     - For **any configured sync account (`sync_self.account_id != ""`)**, startup ALWAYS sets `startup_catchup_pending = true` **BEFORE `AgentEngine::start()`** and **defers durable `sweep_interrupted_runs`** (never emitting a fresh synced `failed` HLC before the first pull!). While offline prior to initial catch-up, the UI projects locally owned non-active runs as interrupted in-memory (read-only projection; user may still explicitly Stop/Retry locally).
     - Likewise, whenever own-origin restored batches apply during pull, persist `sync_self.restore_catchup_active = 1` so even a crash/restart mid-pull keeps durable sweeping deferred.
     - ONLY once pull finishes with **`has_more == false` AND zero pending `sync_staging` rows for `current_account_id`**, clear `startup_catchup_pending = false` & `restore_catchup_active = 0` and notify `AgentEngine` to run durable `sweep_interrupted_runs(this_device_id)` **once** over any genuinely orphaned non-terminal own runs (skipping any run currently live in `active_runs`)! (Unconfigured local-only devices with `account_id == ""` continue sweeping immediately at startup.)
5. **Upgrade Replay (`replay_deferred_and_quarantined`)**:
   - Whenever `app_migrations` bumps on startup (or user clicks `Retry Quarantined`), `SyncEngine` replays rows scoped strictly to `WHERE account_id = current_account_id`:
     - `op_kind = 'append_col_backfill'`: for each now-known column on existing row `pk`, executes **`UPDATE <tbl> SET <col> = ? WHERE <pk> = ?`** (populating the newly recognized extension column instead of hitting `ON CONFLICT DO NOTHING`!) and deletes the replayed deferred row.
     - `op_kind = 'lww_col'` / `'unknown_table'`: applies via the standard `SetCols` / `InsertRow` path.
     - `sync_quarantine`: re-decrypts and re-applies stored `ciphertext` through the normal pipeline.
6. Emit `SyncEvent::RemoteApplied { touched_tables, touched_chat_ids }` to wake `AgentEngine` and UI shells.

### 5.6 Account / Relay Session Transitions, Download-Only Scope, Resumable Backfill & Off-UI-Thread Writes
- **Session Generation (`sync_epoch`) Contract**:
  - On Create / Join / Disconnect / Rotate Key:
    1. Cancel and await/join all previous `SyncTransport` tasks (zero cross-session delayed ACKs; outbox ACKs also assert `sync_epoch == current_epoch`!).
    2. If `account_id` changed (e.g. `A → B`): leave `A`'s namespaced `sync_outbox` / `sync_deferred_ops` / `sync_quarantine` / `sync_local_dead_letter` / `sync_local_receipts` isolated under `account_id = A` (never pushed to or replayed into `B`, and preserved if returning to `A`), reset `sync_self.{received_server_seq, applied_server_seq, last_server_batch_id, backfill_done, backfill_cursor, keycheck_sha256}` for `B`, and increment `sync_epoch += 1`, `log_gen = 1`.
    3. If re-connecting to the **same** `account_id` (Disconnect → re-Join): preserve `sync_local_receipts` for `account_id` (preventing false clone rotation!) and re-stamp any remaining queued `sync_outbox` rows for `account_id` to `sync_epoch = current_epoch` so returning to `A` never strands queued local edits!
- **Two-Step Join with Explicit Upload Consent & `sync_excluded` Scope**:
  - Step 1 (Read-Only Preview): Parses pairing token, enforces `https://`, verifies `keycheck` + reads `sync_devices` preview into memory **without writing or uploading anything**, displays `account_fp`, relay host, paired devices, and `"Local DB has N agent chats"`.
  - Step 2 (User Choice):
    - **"Join & Upload N Local Chats"**: Activates account, pulls remote history, then runs resumable backfill emitting every local row (`AppendOnly` + `LwwColumns`) with its **original stored `(hlc, writer_origin)`** (or `(max(created_ms, 1) << 16, this_device_id)` for pre-sync rows).
    - **"Join & Download Only"**: Atomically at activation (zero race window during the first pull!), marks ALL pre-existing local `agent_chats` as `sync_excluded = 1`, resets local `app_prefs` HLCs to `0` (so remote `app_prefs` converges cleanly), sets `backfill_done = 1`, and begins pulling. During that pull (and all future pulls), any remote op touching an existing `chat_id` **automatically clears `sync_excluded = 0`** for that chat — so Disconnect → re-Join or re-pair after Rotate cleanly restores two-way sync on every already-shared chat while untouched pre-existing local chats stay strictly local (zero ghost/partial chats and zero pull-window race!). Local-only chats show a subtle `Local only` badge with an opt-in **"Share to Synced Account"** action that clears `sync_excluded = 0` and publishes a dependency-complete baseline before further writes sync!
- **Resumable Bounded Backfill**:
  - Walks replicated tables in topological parent-before-child order (`sync_devices`, `app_prefs`, `agent_chats`, `agent_runs`, `agent_turns`, `agent_calls`, `agent_turn_contexts`) skipping `sync_excluded = 1` chats, tracked by `sync_self.backfill_cursor = "<table>:<last_pk>"`.
  - Emits dependency-complete chunks (≤ 64 ops / ≤ 256 KiB compressed per short transaction), yielding between chunks so Mail and Agent writers never starve past `busy_timeout = 5000 ms`.
- **Off-UI-Thread Draft Upsert Law (Both Platforms)**:
  - **Desktop** ([crates/desktop/src/shell/agent_host.rs](file:///Users/andrey.rudenko/code/superapp/crates/desktop/src/shell/agent_host.rs#L117-L128)) AND **Android** ([crates/android-jni/src/lib.rs](file:///Users/andrey.rudenko/code/superapp/crates/android-jni/src/lib.rs#L339)): move `MailDb::open` + `upsert_draft` OFF the GPUI / Android UI main threads into the background `AgentEngine` worker **strictly before** completing `CoreActionReply` — preserving the exact ordering invariant so `mail.send_draft` preview/TOCTOU fingerprint computation always reads the freshly persisted draft while eliminating main-thread SQLite lock stalls and Android 5s ANRs!

---

## 6. Agents Schema Migration & Multi-Device Domain Semantics

### 6.1 Lossless `v2 → v3` UUIDv7 Startup Migration (P0)
- **Single Startup Barrier**: Runs **strictly once at process startup** inside `superapp_storage::ensure_unified_db` / startup bootstrap (guarded by the OS advisory migration lock) **BEFORE** starting `MailEngine`, `AgentEngine`, or `SyncEngine`. Normal `AgentDb::open` only verifies `app_migrations('agents') == 3` and NEVER runs DDL migrations concurrently across the ~30 open sites in `engine.rs`.
- **Exact Safe SQLite Sequence (Verified on Bundled `rusqlite` SQLite, `legacy_alter_table = 0`)**:
  1. Execute `PRAGMA foreign_keys = OFF;` on the dedicated migration connection **BEFORE** `BEGIN IMMEDIATE;` and assert `PRAGMA foreign_keys` returns `0`!
  2. Start `BEGIN IMMEDIATE;`. Re-check `app_migrations('agents') < 3` **inside** the transaction (idempotent guard).
  3. Create all `*_v3` tables using the full explicit v3 DDL (§6.2), with all `REFERENCES` clauses pointing to the **canonical target table names** (`agent_chats(id)`, `agent_runs(id)`, `agent_turns(id)`).
  4. Read all legacy rows ordered by `id ASC`. Mint strictly monotonic **UUIDv7** strings per table in legacy `id ASC` order using a deterministic 12-bit monotonic `rand_a` counter per millisecond (bumping synthetic `ts_ms += 1` if > 4095 rows share a single ms), guaranteeing `new_uuid ASC` preserves 100% of legacy `id ASC` ordering!
  5. Compute `agent_runs.created_hlc` using a real monotonic HLC state seeded from `started_ms` (checked rollover at `u16::MAX` — zero overflow!). Backfill `agent_runs.origin_device_id = this_device_id`.
  6. Copy all rows into `*_v3` tables via the `old_i64 -> new_uuid` maps, renumbering `agent_turns.seq` as per-run `1..N`, and rewriting `agent_turn_contexts.panel_arg` where `panel_kind = 'agent.session'` and `panel_arg = 'chat:<old_id>'` → `'chat:<new_uuid>'`!
  7. Assert exact row-count parity (`old_count == new_count`) and zero unmapped FKs for every table **before** dropping anything.
  8. Drop old tables **strictly children-first** (`agent_turns_fts`, `agent_turn_contexts`, `agent_calls`, `agent_turns`, `agent_runs`, `agent_chats`) — never rename old tables away!
  9. Rename `*_v3` → canonical names, recreate indexes and `TEXT`-ID `agent_turns_fts`, enable FTS5 **`secure-delete`** (`INSERT INTO agent_turns_fts(agent_turns_fts, rank) VALUES('secure-delete', 1)` + rebuild so deleted chat tokens never linger in `agent_turns_fts_data`!), populate FTS for all chats, import legacy `agent_prefs.json` `default_model` into `app_prefs('agents.default_model')`.
  10. Run `PRAGMA foreign_key_check;` (assert 0 rows!), set `app_migrations('agents') = 3`, `COMMIT`.
  11. Execute `PRAGMA foreign_keys = ON;` **after** `COMMIT` (or `ROLLBACK` on error).

### 6.2 Canonical v3 DDL & Sync Policies
Every non-PK column has an explicit `DEFAULT` or accepts `NULL` (enforced by `verify_schema_parity`):

```sql
CREATE TABLE IF NOT EXISTS agent_chats (
  id         TEXT PRIMARY KEY,
  title      TEXT NOT NULL DEFAULT 'New Chat',
  model      TEXT NOT NULL DEFAULT 'claude-opus-5-5',
  created_ms INTEGER NOT NULL DEFAULT 0,
  updated_ms INTEGER NOT NULL DEFAULT 0,
  deleted_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_agent_chats_live_updated
  ON agent_chats(updated_ms DESC, id DESC) WHERE deleted_ms IS NULL;

CREATE TABLE IF NOT EXISTS agent_runs (
  id                   TEXT PRIMARY KEY,
  chat_id              TEXT NOT NULL DEFAULT '' REFERENCES agent_chats(id) ON DELETE CASCADE,
  origin_device_id     TEXT NOT NULL DEFAULT '',
  model                TEXT NOT NULL DEFAULT 'claude-opus-5-5',
  status               TEXT NOT NULL DEFAULT 'pending',
  stop_reason          TEXT,
  error                TEXT,
  input_tokens         INTEGER NOT NULL DEFAULT 0,
  cache_read_tokens    INTEGER NOT NULL DEFAULT 0,
  cache_create_tokens  INTEGER NOT NULL DEFAULT 0,
  output_tokens        INTEGER NOT NULL DEFAULT 0,
  created_hlc          INTEGER NOT NULL DEFAULT 0,
  started_ms           INTEGER NOT NULL DEFAULT 0,
  ended_ms             INTEGER,
  cancel_requested_hlc INTEGER NOT NULL DEFAULT 0,
  cancel_requested_by  TEXT
);
CREATE INDEX IF NOT EXISTS idx_agent_runs_chat_hlc
  ON agent_runs(chat_id, created_hlc DESC, id DESC);

CREATE TABLE IF NOT EXISTS agent_turns (
  id           TEXT PRIMARY KEY,
  chat_id      TEXT NOT NULL DEFAULT '' REFERENCES agent_chats(id) ON DELETE CASCADE,
  run_id       TEXT REFERENCES agent_runs(id) ON DELETE SET NULL,
  seq          INTEGER NOT NULL DEFAULT 0,
  role         TEXT NOT NULL DEFAULT 'user',
  stop_reason  TEXT,
  text_preview TEXT NOT NULL DEFAULT '',
  content_json TEXT NOT NULL DEFAULT '[]',
  created_hlc  INTEGER NOT NULL DEFAULT 0,
  created_ms   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_agent_turns_chat_run_seq
  ON agent_turns(chat_id, run_id, seq ASC, id ASC);

CREATE TABLE IF NOT EXISTS agent_calls (
  id                  TEXT PRIMARY KEY,
  run_id              TEXT NOT NULL DEFAULT '' REFERENCES agent_runs(id) ON DELETE CASCADE,
  turn_id             TEXT REFERENCES agent_turns(id) ON DELETE SET NULL,
  tool_use_id         TEXT NOT NULL DEFAULT '',
  action_name         TEXT NOT NULL DEFAULT '',
  wire_name           TEXT NOT NULL DEFAULT '',
  input_json          TEXT NOT NULL DEFAULT '{}',
  gate                TEXT NOT NULL DEFAULT 'auto',
  status              TEXT NOT NULL DEFAULT 'pending',
  summary_label       TEXT NOT NULL DEFAULT '',
  output_json         TEXT,
  media_refs_json     TEXT NOT NULL DEFAULT '[]',
  approval_meta_json  TEXT,
  created_ms          INTEGER NOT NULL DEFAULT 0,
  ended_ms            INTEGER,
  remote_decision     TEXT,
  remote_decision_hlc INTEGER NOT NULL DEFAULT 0,
  remote_decision_by  TEXT
);
CREATE INDEX IF NOT EXISTS idx_agent_calls_run ON agent_calls(run_id, id ASC);

CREATE TABLE IF NOT EXISTS agent_turn_contexts (
  id                TEXT PRIMARY KEY,
  turn_id           TEXT NOT NULL DEFAULT '' REFERENCES agent_turns(id) ON DELETE CASCADE,
  panel_kind        TEXT NOT NULL DEFAULT '',
  panel_arg         TEXT NOT NULL DEFAULT '',
  panel_title       TEXT NOT NULL DEFAULT '',
  about             TEXT NOT NULL DEFAULT '',
  rendered_markdown TEXT NOT NULL DEFAULT '',
  sql_queries_json  TEXT NOT NULL DEFAULT '[]',
  created_ms        INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_agent_turn_contexts_turn ON agent_turn_contexts(turn_id, id ASC);

-- Local-only derived/scope tables (NEVER synced!)
CREATE VIRTUAL TABLE IF NOT EXISTS agent_turns_fts USING fts5(
  chat_id UNINDEXED, turn_id UNINDEXED, title, text_preview
);

-- Indexed chat_id -> FTS rowid mapping so chunked FTS deletes are strictly O(50) indexed lookups
-- (NEVER scanning the global agent_turns_fts virtual table!)
CREATE TABLE IF NOT EXISTS agent_turns_fts_map (
  chat_id   TEXT NOT NULL,
  turn_id   TEXT NOT NULL,
  fts_rowid INTEGER NOT NULL,
  PRIMARY KEY (chat_id, turn_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS agent_chat_local_state (
  chat_id                    TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE,
  thinking_invalid_up_to_hlc INTEGER NOT NULL DEFAULT 0,
  fts_dirty                  INTEGER NOT NULL DEFAULT 0,
  fts_gen                    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS agent_chat_sync_scope (
  chat_id       TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE,
  sync_excluded INTEGER NOT NULL DEFAULT 0
);
```

| Table | Sync Policy | `required_for_insert` | Local-Only / Derived |
|---|---|---|---|
| `agent_chats` | `LwwColumns` (`soft_delete_col: Some("deleted_ms")`) | `&["created_ms"]` | — |
| `agent_runs` | `LwwColumns` | `&["chat_id"]` | — |
| `agent_turns` | `AppendOnly` | — | — |
| `agent_calls` | `LwwColumns` | `&["run_id"]` | Local `media_refs_json` paths stripped on emit |
| `agent_turn_contexts` | `AppendOnly` | — | — |
| `agent_turns_fts` | `LocalOnly` | — | Updated atomically on local/remote apply; resumable chunked rebuild on resurrection (`fts_dirty`) |
| `agent_chat_local_state` | `LocalOnly` | — | Per-turn thinking watermark + resumable FTS dirty flag |
| `agent_chat_sync_scope` | `LocalOnly` | — | Per-chat `sync_excluded` flag for "Join & Download Only" |
| `app_prefs` | `LwwColumns` | `&[]` | Replaces `agent_prefs.json` |

### 6.3 Soft-Delete Tombstones & Hardened Agent `sql.query` Privacy (P0)
- Deleting a chat sets `agent_chats.deleted_ms = now` and flags `agent_chat_local_state(fts_dirty = 1, fts_gen = fts_gen + 1)` in O(1) time (never running an unbounded FTS scan inside the write transaction!). All UI FTS searches in `AgentDb` `JOIN agent_chats c ON c.id = f.chat_id AND c.deleted_ms IS NULL` so deleted chats vanish from UI search immediately at 0 ms, while the background resumable FTS projector cleans/rebuilds `fts_dirty = 1` chats in bounded 50-row chunks via indexed **`agent_turns_fts_map`** lookups (with FTS5 `secure-delete` enabled so purged tokens are scrubbed from `agent_turns_fts_data`). No destructive local row deletion occurs in Sync v1 (keeping long-offline resurrection 100% lossless!).
- **Hardened Per-Query Random-Nonce `TEMP VIEW` + Authorizer (Verified on SQLite 3.51)**:
  - Each `sql.query` invocation opens a **dedicated fresh `open_ro` connection** (never pooled across queries!). Before `PRAGMA query_only = ON`, generate a fresh 128-bit CSPRNG prefix `__sa_ro_<32hex>_`:
    - Create five inner guarded views (`__sa_ro_<nonce>_agent_chats`, `..._agent_runs`, `..._agent_turns`, `..._agent_calls`, `..._agent_turn_contexts`) each filtering to `deleted_ms IS NULL` via live `main.agent_chats`.
    - Create five public shadow views (`TEMP VIEW agent_chats AS SELECT ... FROM temp.__sa_ro_<nonce>_agent_chats`, etc.).
  - `validate_single_readonly_sql` rejects any SQL containing `"__sa_ro_"` (case-insensitive) BEFORE prepare (closing even theoretical CTE-name spoofing if a nonce were ever printed by `EXPLAIN QUERY PLAN`!).
  - The SQLite C-level authorizer in [crates/storage/src/query.rs](file:///Users/andrey.rudenko/code/superapp/crates/storage/src/query.rs#L80-L99) enforces THREE strict rules:
    1. **Deny `temp` schema introspection**: block ALL reads of `sqlite_temp_master`, `sqlite_temp_schema`, and `temp.sqlite_master` / `temp.sqlite_schema`.
    2. **Strict allowlist on `main.agent_*`**: deny ANY `AuthAction::Read` where `database_name == Some("main")` and `table_name` is in `{agent_chats, agent_runs, agent_turns, agent_calls, agent_turn_contexts}` UNLESS `ctx.accessor` equals one of THIS connection's five exact secret `__sa_ro_<nonce>_*` view names! Direct `main.agent_*`, `WITH leak AS (SELECT * FROM main.agent_chats)`, `WITH agent_chats AS (...)`, AND `WITH "__sa_ro_..." AS (...)` are ALL blocked!
    3. **Deny raw `agent_turns_fts`, FTS5 shadow tables & internal sync/scope tables**: mark `agent_turns_fts` `hidden_from_agent = true` in `AGENTS_TABLES` (agents search live chat text directly via the guarded `agent_chats` and `agent_turns` views!) and unconditionally deny ALL reads of `agent_turns_fts`, `agent_turns_fts_map`, `agent_turns_fts_{data,idx,content,docsize,config}`, `agent_chat_local_state`, `agent_chat_sync_scope`, and all internal `sync_*` tables in `query.rs`'s authorizer — eliminating ANY async cleanup window where raw `agent_turns_fts MATCH ?` could expose deleted chat text!
- **Resumable Indexed FTS Projector (Both Delete & Resurrection — Zero Global Scans!)**:
  - `AgentDb` records every FTS insertion `(chat_id, turn_id, last_insert_rowid())` in `agent_turns_fts_map`.
  - Background FTS projector processes `fts_dirty = 1` chats in strictly **O(50) indexed chunks**:
    - For deleted chats (`deleted_ms IS NOT NULL`): reads up to 50 `fts_rowid`s from **`agent_turns_fts_map WHERE chat_id = ? LIMIT 50`** (PK index range seek — zero virtual-table scan!), runs `DELETE FROM agent_turns_fts WHERE rowid IN (...)` + deletes those map rows in one tiny txn, repeating until empty and clearing `fts_dirty = 0` iff `fts_gen` unchanged!
    - For resurrected chats (`deleted_ms IS NULL`): rebuilds up to 50 turns per short txn via `agent_turns_fts_map`, clearing `fts_dirty = 0` iff `fts_gen` unchanged.

### 6.4 Single-Owner-Per-Run, Durable Admission Guards & Startup Reconciliation (P0/P1)
- **Strict Ownership Invariant**:
  - Only `run.origin_device_id == this_device_id` may mutate `agent_runs.{status, stop_reason, error, *_tokens, ended_ms}`, `agent_calls.{status, output_json, summary_label, ended_ms}`, or append `agent_turns` for `run_id`.
  - **Latest run selection** in `hydrate()` and `load_chat_detail()` uses **`ORDER BY created_hlc DESC, id DESC LIMIT 1`** (never `ORDER BY id DESC`).
  - **Legal terminal-state CAS on origin**: `done`, `failed`, and `stopped` are terminal; origin NEVER overwrites `done` with `stopped` and checks status inside an `IMMEDIATE` transaction before every transition.
- **Remote Stop & Remote Refuse (Sticky Monotone Request Columns)**:
  - Non-origin **Stop**: writes `agent_runs.cancel_requested_hlc = max(current, op_hlc)`, `cancel_requested_by = this_device_id` (NEVER touches `agent_runs.status`).
  - Non-origin **Refuse**: writes `agent_calls.remote_decision = 'refused'`, `remote_decision_hlc = max(current, op_hlc)`, `remote_decision_by = this_device_id` (NEVER touches `agent_calls.status` or inserts a `tool_results` turn).
  - Non-origin **`Allow`** is disabled in UI and rejected by `AgentEngine` (`origin_device_id != this_device_id`).
- **Durable SQLite Admission Guards + Startup Level-Triggered Scan (Not Event-Only!)**:
  - **`claim_approval_resolution(run_id, call_id, allow, this_device_id)`** checks ALL of the following atomically inside ONE `IMMEDIATE` transaction:
    1. Parent chat exists with `deleted_ms IS NULL`.
    2. `agent_runs.origin_device_id == this_device_id`, `status == 'waiting_approval'`, AND `cancel_requested_hlc == 0`.
    3. `agent_calls.status == 'awaiting_approval'` AND (when `allow == true`: `agent_calls.remote_decision IS NULL`!).
    4. If `cancel_requested_hlc > 0` or `remote_decision == 'refused'`, an `allow == true` request fails closed cleanly and settles the refusal/stop instead!
  - Every origin run step (`update_run_status`, before each Anthropic request, before each tool call execution, `is_call_live`, and right after registering `approval_waiters`) re-checks `cancel_requested_hlc == 0 && deleted_ms IS NULL` in SQLite!
  - **Startup Level-Triggered Reconciliation**: On `AgentEngine::start()`, right after `sweep_interrupted_runs(this_device_id)`, run `reconcile_pending_remote_signals(this_device_id)` to immediately process any persisted `cancel_requested_hlc > 0` or `remote_decision == 'refused'` on locally owned `waiting_approval` runs that arrived before restart!
  - **Live Event Reconciliation (`AgentEngine::notify_external_db_change`)**:
    1. If `app_prefs` changed → immediately refresh `cached_default_model`!
    2. Re-runs `reconcile_pending_remote_signals(this_device_id)` + wakes/cancels active `approval_waiters` and `run_cancels`. If origin ALREADY executed `Allow` (`status` is `running`/`done`) before an offline `remote_decision == 'refused'` arrived, origin's real executed outcome (`done`) stands in the audit trail, with a subtle UI note (`"Executed on MacBook before remote refusal synced"`).
- **Offline Origin Takeover ("Continue Here")**:
  - When a remote device owns a live/waiting run and appears away, non-origin offers **`Continue Here`** with an explicit warning (*"MacBook may still have unsynced in-flight actions; continue on this device?"*).
  - Confirming writes `cancel_requested_hlc` on the old run and starts a **brand-new `run_id`** owned by the local device (`created_hlc > max chat created_hlc`) — NEVER mutating or appending turns into the old `run_id`.
- **Origin-Scoped Crash Recovery & Tool Settling**:
  - `sweep_interrupted_runs(this_device_id)` ONLY sweeps runs where `origin_device_id = ?1 OR origin_device_id = ''`, AND for configured sync accounts (`account_id != ""`) is ALWAYS deferred until initial/restore catch-up completes (`has_more == false` and empty `sync_staging`, §5.5) — preventing a restored mid-run backup from emitting a fresh `failed` HLC before its historical `done` batch pulls!
  - `settle_open_tool_turns(chat_id, this_device_id)` ONLY persists synthetic `tool_results` into a trailing run owned by `this_device_id`; unresolved remote `tool_use` turns are settled strictly in-memory inside `build_messages_for_request`.

### 6.5 Run-Grouped Turn Ordering, Mixed Server/Client Tool Normalization & Per-Turn Thinking Watermark (P1)
1. **Run-Atomic Ordering**:
   ```sql
   SELECT t.* FROM agent_turns t
   LEFT JOIN agent_runs r ON r.id = t.run_id
   WHERE t.chat_id = ?1
   ORDER BY COALESCE(r.created_hlc, t.created_hlc) ASC,
            COALESCE(t.run_id, '') ASC,
            t.seq ASC,
            t.id ASC
   ```
2. **Active-Run Context & Mixed Server/Client Tool Normalization (`build_messages_for_request`)**:
   - Takes `active_run_id: Option<&str>` and `pause_turn_turn_id: Option<&str>` so continuation is bound to the exact active run rather than blindly assuming the active run is the chat's last row after an offline concurrent run lands!
   - When continuing an active live run (`active_run_id = Some(rid)`), **freeze the set of included prior `run_id`s at run start** (only runs already settled when `rid` started, with `created_hlc < active_run.created_hlc`) so neither later concurrent runs nor late-arriving offline runs can mutate the active run's prompt prefix mid-tool-loop! Append `rid`'s own turns strictly at the tail!
   - When `pause_turn_turn_id == Some(tid)` matches the tail assistant turn (`stop_reason == Some("pause_turn")`), preserves that trailing assistant turn and its unresolved `server_tool_use` blocks verbatim!
   - **Mixed `server_tool_use` + client `tool_use` (`stop_reason == "tool_use"`)**:
     - Whenever an `assistant` turn contains an unresolved `server_tool_use` block (whether `stop_reason == "pause_turn"` OR mixed `stop_reason == "tool_use"`), its immediately following `tool_results` turn MUST stay **strictly `tool_result`-only** — NEVER coalescing ordinary `user` text from a concurrent run into that `tool_results` message!
     - Deduplicates duplicate client `tool_result` blocks (keeping first valid per `tool_use_id`), drops orphan `tool_result` blocks not matching the preceding assistant turn, and synthesizes in-memory `tool_result(is_error: true, content: "Cancelled: round interrupted")` for any unresolved client `tool_use_id` before a subsequent turn.
     - For pure client-tool boundaries (no unresolved `server_tool_use`), if an adjacent `tool_results` turn and regular `user` turn must be coalesced, **always place all `tool_result` blocks FIRST** in `content[]` before any `text` blocks.
3. **Per-Turn Thinking Prefix Watermark (Zero Clobbering of Active Run's Own Thinking!)**:
   - `agent_chat_local_state.thinking_invalid_up_to_hlc` advances ONLY on **prefix-altering** remote turn inserts (when a remote run lands with `created_hlc` earlier than the chat's existing newest run, or when remote turns authored by another device arrive while no local run is actively mid-round), NEVER raising above an active run's open tool-loop turns!
   - `build_messages_for_request` drops `thinking`/`redacted_thinking` blocks ONLY for historical turns with `turn.created_hlc <= thinking_invalid_up_to_hlc` (and at/after any synthetic normalization or missing-media mutation point), always exempting the active run's currently open `tool_use` round!
   - Every **new** assistant turn generated locally by this device receives `turn.created_hlc > thinking_invalid_up_to_hlc` (§5.3), keeping newly generated thinking blocks **100% preserved** across multi-tool rounds. Existing `strip_prior_thinking` 400 self-heal in `engine.rs:1331-1342` remains as defense-in-depth.

### 6.6 Sanitized Media Refs & Frozen Context Pills
- `StoredMediaRef` gains `#[serde(default)] pub message_id: Option<String>` and `pub attachment_id: Option<String>`.
- `SyncTx` strips `path` to `""` when serializing `agent_calls.media_refs_json` (zero macOS/Android path leakage).
- On a remote device, `build_messages_for_request` checks local Mail `attachments.local_path` by `(message_id, attachment_id)` if cached; otherwise empty `path` triggers `missing_media`, cleanly dropping stale thinking blocks and informing Claude it can re-read via `mail.read_attachment`.
- `agent_turn_contexts.rendered_markdown` syncs verbatim so frozen Context Inspector pills work completely offline, and deterministic Mail thread IDs (`<account_id>:t:<remote_thread_id>`) make **Go to Panel** work across devices.

### 6.7 Complete Core / Desktop / Android UUIDv7 Refactor Scope
Switching `chat_id`, `run_id`, `turn_id`, `call_id`, and `context_id` from `i64`/`Long` to `String` UUIDv7 touches:
- **`crates/core`**: `agent_model.rs`, `effects.rs`, `registry.rs` (`ColumnDoc` `INTEGER` → `TEXT`), `ui.rs`, `apps/agents.rs` (`parse_chat_id` → `Option<&str>`), `state/mod.rs`, `state/agent_ops.rs`.
- **`crates/agents`**: `db.rs`, `engine.rs` (all `HashMap<i64, ...>` maps → `HashMap<String, ...>`), `anthropic.rs`, `credentials.rs`, `tests/agent_e2e.rs`.
- **`crates/desktop`**: `render_agent.rs`, `render_ui.rs`, `shell/mod.rs`, `shell/agent_host.rs`, `shell/actions.rs`, `tests/`.
- **`crates/android-jni` & `android/`**: `crates/android-jni/src/{lib,dto,command,dispatch,snapshot,tests}.rs`, `CoreBridge.kt`, `SnapshotCodec.kt`, `AgentBricks.kt`, `MailPlatformBridge.kt`, `android/app/src/test/resources/golden_snapshots.json`.

---

## 7. `system.sync` Panel UX (Desktop + Galaxy Fold 8 Parity)

Strictly follows [DESIGN.md](file:///Users/andrey.rudenko/code/superapp/docs/DESIGN.md) (**monochrome light, zero eyebrows, zero decorative chrome, Bottom Action Bar actions, zero custom bricks**):
- Registered as `system.sync` (`default_arg: "status"`, `5u` width, launcher root **"Device Sync"**, linked from `?` Help modal).
- Built from existing `Header`, `Meta`, `Form`, `ListView`, `Text`:
  1. **`Header`**: `device sync` + inline status (`Synced · 12s ago`, `Syncing…`, `Offline · 2 pending`, `Not configured`, or Vermilion `Wrong Sync Key` / `Relay Keycheck Tampered` / `Storage quota near limit`).
  2. **`Meta`** (when configured): Account Fingerprint (`a1b2-c3d4`), Relay Host, This Device (`MacBook Pro · 9f3a1c2b`), Pending Outbox, Synced Seq (`#142`), Quarantined/Deferred counts (if > 0).
  3. **`Form`**:
     - Device Name (editable anytime; replicates to `sync_devices`).
     - **Not configured**:
       - *Join Existing Account*: Masked Pairing Token input → **`Preview Account`** → displays Account Fingerprint + Paired Devices + local chat count → **`Join & Upload N Chats`** or **`Join & Download Only`** (marks existing local chats `sync_excluded = 1` with per-chat opt-in *"Share to Synced Account"*).
       - *Create New Account*: HTTPS Relay URL + optional masked Relay Access Token → **`Create Account`**.
     - **Configured**:
       - Bottom Actions: **`Sync Now (r)`**, **`Copy Pairing Token (c)`** (sensitive `.currentHostOnly`/`EXTRA_IS_SENSITIVE` 60s auto-clearing clipboard, never enters `EffectLog`), **`Save Name`**, **`Rotate Sync Key`**, **`Retry Quarantined`** (visible only when `quarantined_count > 0`), **`Disconnect`** (`Tone::Alert`, preserves local SQLite data).
  4. **`ListView` (Paired Devices)**: Rows from `sync_devices` showing device name, platform (`macOS` / `Android`), short ID, last seen timestamp, and `(this device)` tag.
- **Alert Hygiene**: Unreachable relay / offline mode stays quiet in `system.sync` (never emits Vermilion alerts). Auth (`401`/`403`), `WrongSyncKey`, `RelayKeycheckTampered`, `507` quota exhaustion, or quarantined batches emit one actionable global alert opening `system.sync`.

---

## 8. Testing & Verification Plan

Integrated into [scripts/verify.sh](file:///Users/andrey.rudenko/code/superapp/scripts/verify.sh) following [TESTING.md](file:///Users/andrey.rudenko/code/superapp/docs/TESTING.md):

1. **Layer 1 — Cloudflare Worker & DO (`workers/sync-relay`, Vitest + Miniflare)**:
   - Self-authenticating `account_id` mismatch rejection (`401`/`403`), `RELAY_ACCESS_TOKEN` gate, separate `X-Superapp-Admin-Token` enforcement on `PUT /keycheck` (immutable `409` on mismatch) and `DELETE /v1/accounts/:id`, binary push/pull encoding, `2 MiB` aggregate & `512 KiB` per-batch caps, idempotent duplicate `batch_id`, `pull` always returning ≥ 1 batch, `409 Conflict` continuity check on PITR/reset rollback, `507` high-water/quota cap, WS Hibernation stale-socket closure + peer `HeadAdvanced` broadcast + `"ping"`/`"pong"` auto-response.
2. **Layer 2 — `crates/storage` & `crates/sync` Unit + Adversarial Convergence Suite**:
   - HKDF domain separation (auth/enc/admin/fp), versioned AAD tamper tests (mutating version/account/batch_id/origin/nonce/tag/inner-JSON all fail), decompression-bomb rejection, pinned `keycheck` distinguishing `WrongSyncKey` vs `RelayKeycheckTampered` vs single corrupt batch quarantine.
   - Schema parity test verifying every `SyncTablePolicy` table in `AppRegistry` (TEXT PK, defaults/nullable non-PK cols).
   - Real file-backed **bundled `rusqlite`** SQLite WAL tests:
     - **v2 → v3 migration**: populated DB with chats/runs/turns/calls/contexts/FTS/`chat:<int>` panel args; asserts exact row counts, FK preservation, identical call/context order (including same-millisecond rows!), `PRAGMA integrity_check`, `PRAGMA foreign_key_check`, rollback on injected fault, and startup barrier idempotency.
     - **Partial LWW upsert + `ON CONFLICT DO NOTHING` + `defer_foreign_keys` rollback**: proves partial `SetCols` never fails `NOT NULL`, missing rows park in `sync_pending_cells`, failed `COMMIT` rolls back and releases WAL lock immediately, and transient `SQLITE_BUSY` retries instead of quarantining.
     - **Same-device old-DB restore + `409` PITR + cloned `device_id`**: restores older DB snapshot → recovers newer own-origin batches without false rotation; `409` / Disconnect → re-Join keeps receipts and does NOT rotate; true Migration Assistant clone (`install_fp` mismatch or same-`origin_seq` conflicting `batch_id`) rotates ONLY one copy, re-stamps outbox & receipts, cancels stale non-terminal runs, converges cleanly.
     - **Backfill / PITR equal-HLC tie-break test**: two devices write equal-HLC conflict; stale third device re-announces preserving original `(hlc, writer_origin)` → tie-break winner never flips!
     - **Skewed future-clock remote cell → local edit convergence**: peer writes 1 year in the future → local device clamps global `last_hlc` yet per-cell monotone HLC beats the skewed winner → all peers converge!
     - **Account switching (`A → B → A`) with delayed in-flight ACK, deferred ops & dead-letter rows**: verifies `account_id`/`sync_epoch` isolation, zero cross-account replay or leakage, and full baseline recovery.
     - **Version skew & `AppendOnly` extension-column replay**: old client receives `InsertRow` with unknown column → stores `append_col_backfill` in `sync_deferred_ops` → upgrades schema → replays `UPDATE` filling `new_peer_field` (proving it is NOT left `NULL`!).
     - **Download-Only scope test**: edit/send in a pre-existing `sync_excluded = 1` chat emits zero ops; opting into *"Share to Synced Account"* publishes complete baseline then incremental ops cleanly.
     - **Multi-part atomic groups, field caps & whole-group dead-letter**: >256 KiB compressed group applies atomically across FKs; >4 MiB compressible and >512 KiB incompressible inputs rejected/bounded pre-commit; permanent 4xx moves entire `group_id` to `sync_local_dead_letter` without wedging FIFO.
     - **File-WAL backfill & large-chat resurrection under concurrent Mail + Agent writes**: verifies resumable bounded backfill and 50-turn resumable FTS rebuild never starve concurrent writers past `busy_timeout`.
     - **Unbypassable SQL privacy authorizer test**: verifies `SELECT * FROM agent_chats` hides deleted chats, while `SELECT * FROM main.agent_chats`, `WITH leak AS (SELECT * FROM main.agent_chats) ...`, `WITH agent_chats AS (SELECT * FROM main.agent_chats) ...`, nested CTEs, `SELECT * FROM temp.sqlite_master`, and `SELECT * FROM sync_outbox` are ALL denied!
3. **Layer 3 — Two/Three-Device Agents Integration Tests (`crates/agents` + `crates/sync`)**:
   - Full chat + frozen context pills + tool calls + `app_prefs` (`default_model` live refresh) sync + FTS5 search + chat resurrection FTS rebuild (including offline >30 days!).
   - Concurrent offline runs on same chat + **`pause_turn` continuation across sync** + **mixed `server_tool_use` + client `tool_use` (`stop_reason = tool_use`)** + interrupted mid-chat `tool_use` + `tool_result`-first coalescing + duplicate/orphan `tool_result` cleanup + per-turn `thinking_invalid_up_to_hlc` watermark (preserving newly generated thinking in the active run!).
   - **Two concurrent remote Refuses + origin `Allow` race + Stop received before restart/Allow**: verifies durable SQLite admission CAS blocks Allow after persisted Stop/Refuse even across restart without a fresh event, origin's already-executed `Allow` stays accurate in audit trail, zero duplicate `tool_results`, live origin `approval_waiters` wakes cleanly, and `Continue Here` spawns a new run without mutating origin's run.
   - Origin-scoped `sweep_interrupted_runs`, sanitized `media_refs_json`, off-UI-thread draft upsert completing before `mail.send_draft` fingerprint computation, and zero plaintext secrets in `EffectLog`/`Debug`/`Serialize`/`system.effects_recent`.
4. **Layer 4 — Desktop GPUI, Android JNI/Kotlin & Full Gate (`./scripts/verify.sh --full`)**:
   - GPUI `VisualTestContext` tests for `system.sync` (two-step Join preview/consent, create, `.currentHostOnly`/concealed copy-token redaction, rotate key, disconnect) and remote-origin/local-only chat badges.
   - Android JVM/JNI tests: failed `SharedPreferences.commit()` propagation, `KeyInvalidated` handling, `EXTRA_IS_SENSITIVE` clipboard flag, `SuperappContractTest` + updated `golden_snapshots.json` (`allWarningsAsErrors = true`).
   - Full `./scripts/verify.sh --full` green with zero warnings.

---

## 9. Phased Implementation Milestones

- **M1 — Cloudflare Worker Sync Relay (`workers/sync-relay/`)**:
  - `AccountSyncDO` SQLite schema (batches, meta/keycheck/admin_token_sha256, chunked snapshot tables), self-authenticating `account_id` + optional `RELAY_ACCESS_TOKEN` + separate `X-Superapp-Admin-Token`, binary push/pull, `409` continuity check, `507`/high-water quota policy, WebSocket Hibernation + stale-socket cleanup + ping/pong auto-response, Wrangler config & Miniflare tests.
- **M2 — Reusable Sync Substrate (`crates/storage` + `crates/sync`)**:
  - `SyncTablePolicy` in `AppRegistry` + parity tests, account-namespaced `sync_*` & `app_prefs` tables, unbypassable random-nonce `open_ro` `TEMP VIEW` + authorizer, per-cell/per-run causal HLC monotonicity + global clamp, `SyncTx` (per-cell `(hlc, writer_origin)` + multi-part groups + pre-commit bounds), XChaCha20-Poly1305 + versioned AAD + `flate2` + decompression cap + pinned `keycheck`, `SyncTransport` (`HttpWsTransport` + `InMemoryTransport`), `SyncEngine` (`sync_epoch`, restore/clone detection, `409` recovery, resumable backfill, deferred/quarantine replay), durable `SyncCredentialStore`, full adversarial convergence suite.
- **M3 — Agents UUIDv7 Migration & Sync Integration (`crates/core` + `crates/agents`)**:
  - Startup barrier lossless `v2 → v3` UUIDv7 migration (bundled `rusqlite`), full `String` ID refactor (§6.7), `SyncTx` integration, soft-delete tombstones + resumable `fts_dirty` resurrection, `sync_excluded` Download-Only scope, single-owner-per-run + durable Stop/Refuse admission CAS + startup level-triggered scan + `Continue Here`, run-grouped ordering + active-run/mixed-server-tool safe normalization + per-turn `thinking_invalid_up_to_hlc` watermark, origin-scoped crash sweep, sanitized `media_refs_json`, multi-device Agents E2E suite.
- **M4 — `system.sync` Panel, Desktop GPUI & Android Fold 8 Parity**:
  - `system.sync` panel (two-step Join preview/consent, Rotate Sync Key, Device list) + handle-only `Effect::Sync*`, Desktop `sync_host.rs` + off-UI-thread ordered draft upsert + `.currentHostOnly`/concealed 60s clipboard, Android JNI durable credential bridge + `dataExtractionRules` + off-main-thread ordered draft upsert + `EXTRA_IS_SENSITIVE` 60s clipboard + `SnapshotCodec.kt`/`AgentBricks.kt` UUIDv7 migration + `onResume` kick, GPUI & Kotlin tests, `./scripts/verify.sh --full`.
- **M5 — Compaction Snapshots & Polish (Follow-up)**:
  - Chunked encrypted snapshot upload (`PUT /snapshot`) + mandatory `410 Gone` client recovery + safe relay log pruning + coordinated irreversible deleted-chat compaction, optional ephemeral live `StreamDelta` WS broadcast, QR code pairing UI.
