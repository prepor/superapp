/**
 * `AccountSyncDO`: Per-account SQLite-backed Cloudflare Durable Object for Superapp v2 E2EE Sync.
 *
 * Responsibilities:
 * - Zero-knowledge storage of opaque client-encrypted binary sync batches with monotonic `server_seq`
 * - Immutable AEAD keycheck sentinel + separate HKDF admin-delete capability + `410 account_retired` tombstone
 * - Continuity check (`409 cursor_diverged`) protecting against DO PITR / log reset silent skips
 * - Storage quota & high-water tracking (`507 Insufficient Storage` before DO capacity hard failure)
 * - Chunked snapshot tables reserved for M5 compaction (<= 1 MiB chunks, well below CF 8 MB BLOB cap)
 * - WebSocket Hibernation (`ping` -> `pong` auto-response, stale-socket replacement, `head` broadcasts)
 */

import { DurableObject } from "cloudflare:workers";
import {
  DEVICE_ID_RE,
  MAX_BATCHES_PER_PULL,
  MAX_KEYCHECK_BYTES,
  MAX_PULL_BODY_BYTES,
  MAX_PUSH_BODY_BYTES,
  PayloadTooLargeError,
  PullBatchRow,
  UUID_RE,
  WireFormatError,
  constantTimeEqualBytes32,
  decodePushFrame,
  encodePullResponse,
  jsonResponse,
  readBoundedBody,
  sha256Utf8,
} from "./wire";

export interface SyncRelayEnv {
  ACCOUNT_SYNC: DurableObjectNamespace<AccountSyncDO>;
  RELAY_ACCESS_TOKEN?: string;
  DO_STORAGE_QUOTA_BYTES?: string;
}

interface WsAttachment {
  deviceId: string;
}

const DEFAULT_QUOTA_BYTES = 1024 * 1024 * 1024; // 1 GiB (CF Free plan DO SQLite cap)

export class AccountSyncDO extends DurableObject<SyncRelayEnv> {
  private readonly sql: SqlStorage;

  constructor(ctx: DurableObjectState, env: SyncRelayEnv) {
    super(ctx, env);
    this.sql = ctx.storage.sql;

    // Zero-billing keepalive response while hibernated.
    this.ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));

    this.ctx.blockConcurrencyWhile(async () => {
      this.initSchema();
    });
  }

  private initSchema(): void {
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS meta (
        key   TEXT PRIMARY KEY,
        value BLOB NOT NULL
      );

      CREATE TABLE IF NOT EXISTS batches (
        server_seq INTEGER PRIMARY KEY AUTOINCREMENT,
        batch_id   TEXT NOT NULL UNIQUE,
        origin     TEXT NOT NULL,
        created_ms INTEGER NOT NULL,
        payload    BLOB NOT NULL
      );
      CREATE INDEX IF NOT EXISTS idx_batches_origin ON batches(origin, server_seq);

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
    `);
  }

  private quotaBytes(): number {
    const raw = this.env.DO_STORAGE_QUOTA_BYTES;
    if (raw) {
      const parsed = Number(raw);
      if (Number.isFinite(parsed) && parsed > 0) {
        return parsed;
      }
    }
    return DEFAULT_QUOTA_BYTES;
  }

  private getMetaBlob(key: string): Uint8Array | null {
    const rows = this.sql.exec("SELECT value FROM meta WHERE key = ?", key).toArray();
    const row = rows[0];
    if (!row) return null;
    const v: unknown = row.value;
    if (v instanceof ArrayBuffer) return new Uint8Array(v);
    if (v instanceof Uint8Array) return v;
    return null;
  }

  private getMetaInt(key: string, fallback: number): number {
    const blob = this.getMetaBlob(key);
    if (!blob) return fallback;
    const text = new TextDecoder().decode(blob);
    const n = Number(text);
    return Number.isFinite(n) ? n : fallback;
  }

  private isRetired(): boolean {
    return this.getMetaBlob("retired_ms") !== null;
  }

  private getHeadSeq(): number {
    const rows = this.sql.exec("SELECT COALESCE(MAX(server_seq), 0) AS h FROM batches").toArray();
    const h = Number(rows[0]?.h ?? 0);
    return Number.isFinite(h) ? h : 0;
  }

  private getMinRetainedSeq(): number {
    return this.getMetaInt("min_retained_seq", 1);
  }

  private checkContinuity(
    since: number,
    sinceBatchId: string,
    headSeq: number,
    minRetainedSeq: number,
  ): { ok: true } | { ok: false; status: 409 | 410; body: Record<string, unknown> } {
    if (since > headSeq) {
      return {
        ok: false,
        status: 409,
        body: { error: "cursor_diverged", head_seq: headSeq },
      };
    }
    if (minRetainedSeq > 1 && since < minRetainedSeq - 1) {
      return {
        ok: false,
        status: 410,
        body: {
          error: "snapshot_required",
          min_retained_seq: minRetainedSeq,
          head_seq: headSeq,
        },
      };
    }
    if (since > 0 && since >= minRetainedSeq) {
      if (!UUID_RE.test(sinceBatchId)) {
        return {
          ok: false,
          status: 409,
          body: { error: "cursor_diverged", head_seq: headSeq },
        };
      }
      const rows = this.sql
        .exec("SELECT batch_id FROM batches WHERE server_seq = ?", since)
        .toArray();
      const stored = rows[0]?.batch_id;
      if (typeof stored !== "string" || stored !== sinceBatchId) {
        return {
          ok: false,
          status: 409,
          body: { error: "cursor_diverged", head_seq: headSeq },
        };
      }
    }
    return { ok: true };
  }

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const parts = url.pathname.split("/").filter(Boolean);
    // Worker forwards `/v1/accounts/:id` or `/v1/accounts/:id/:action`
    const action = parts.length >= 4 ? parts[3] : "";

    if (request.method === "DELETE" && action === "") {
      return this.handleDelete(request);
    }
    if (action === "keycheck") {
      if (request.method === "GET") return this.handleGetKeycheck();
      if (request.method === "PUT") return this.handlePutKeycheck(request);
      return jsonResponse({ error: "method_not_allowed" }, 405);
    }
    if (action === "push") {
      if (request.method !== "POST") return jsonResponse({ error: "method_not_allowed" }, 405);
      return this.handlePush(request);
    }
    if (action === "pull") {
      if (request.method !== "GET") return jsonResponse({ error: "method_not_allowed" }, 405);
      return this.handlePull(url);
    }
    if (action === "ws") {
      if (request.method !== "GET") return jsonResponse({ error: "method_not_allowed" }, 405);
      return this.handleWebSocket(request);
    }
    return jsonResponse({ error: "not_found" }, 404);
  }

  private handleGetKeycheck(): Response {
    if (this.isRetired()) {
      return jsonResponse({ error: "account_retired" }, 410);
    }
    const sentinel = this.getMetaBlob("keycheck");
    if (!sentinel) {
      return jsonResponse({ error: "keycheck_not_found" }, 404);
    }
    return new Response(sentinel, {
      status: 200,
      headers: {
        "content-type": "application/octet-stream",
        "cache-control": "no-store",
      },
    });
  }

  private async handlePutKeycheck(request: Request): Promise<Response> {
    if (this.isRetired()) {
      return jsonResponse({ error: "account_retired" }, 410);
    }
    const adminToken = request.headers.get("x-superapp-admin-token")?.trim() ?? "";
    if (!adminToken) {
      return jsonResponse({ error: "missing_admin_token" }, 401);
    }
    let body: Uint8Array;
    try {
      body = await readBoundedBody(request, MAX_KEYCHECK_BYTES);
    } catch (err) {
      if (err instanceof PayloadTooLargeError) {
        return jsonResponse({ error: "keycheck_too_large" }, 413);
      }
      return jsonResponse({ error: "invalid_body" }, 400);
    }
    if (body.byteLength < 41) {
      return jsonResponse({ error: "keycheck_too_short" }, 400);
    }
    const adminSha = await sha256Utf8(adminToken);

    const outcome = this.ctx.storage.transactionSync((): "ok" | "retired" | "conflict" => {
      if (this.isRetired()) {
        return "retired";
      }
      const existingSentinel = this.getMetaBlob("keycheck");
      const existingAdminSha = this.getMetaBlob("admin_token_sha256");
      if (existingSentinel !== null || existingAdminSha !== null) {
        const sameAdmin =
          existingAdminSha !== null && constantTimeEqualBytes32(existingAdminSha, adminSha);
        const sameBody =
          existingSentinel !== null &&
          existingSentinel.byteLength === body.byteLength &&
          existingSentinel.every((b, idx) => b === body[idx]);
        return sameAdmin && sameBody ? "ok" : "conflict";
      }
      this.sql.exec("INSERT INTO meta (key, value) VALUES ('keycheck', ?)", body);
      this.sql.exec("INSERT INTO meta (key, value) VALUES ('admin_token_sha256', ?)", adminSha);
      return "ok";
    });

    if (outcome === "retired") {
      return jsonResponse({ error: "account_retired" }, 410);
    }
    if (outcome === "conflict") {
      return jsonResponse({ error: "immutable_keycheck" }, 409);
    }
    return jsonResponse({ ok: true }, 200);
  }

  private async handleDelete(request: Request): Promise<Response> {
    const adminToken = request.headers.get("x-superapp-admin-token")?.trim() ?? "";
    if (!adminToken) {
      return jsonResponse({ error: "missing_admin_token" }, 401);
    }
    const adminSha = await sha256Utf8(adminToken);

    let retiredMs = Date.now();

    const outcome = this.ctx.storage.transactionSync((): "ok" | "not_initialized" | "forbidden" => {
      const storedAdminSha = this.getMetaBlob("admin_token_sha256");
      if (storedAdminSha === null) {
        return "not_initialized";
      }
      if (!constantTimeEqualBytes32(storedAdminSha, adminSha)) {
        return "forbidden";
      }

      const existingRetired = this.getMetaInt("retired_ms", 0);
      if (existingRetired > 0) {
        retiredMs = existingRetired;
        return "ok";
      }
      this.sql.exec("DELETE FROM batches");
      this.sql.exec("DELETE FROM snapshot_chunks");
      this.sql.exec("DELETE FROM snapshot_manifests");
      this.sql.exec(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('retired_ms', ?)",
        new TextEncoder().encode(String(retiredMs)),
      );
      return "ok";
    });

    if (outcome === "not_initialized") {
      return jsonResponse({ error: "account_not_initialized" }, 404);
    }
    if (outcome === "forbidden") {
      return jsonResponse({ error: "invalid_admin_token" }, 403);
    }

    // Notify and close all active hibernated WebSockets immediately.
    const retiredMsg = JSON.stringify({ type: "account_retired" });
    for (const ws of this.ctx.getWebSockets()) {
      try {
        ws.send(retiredMsg);
        ws.close(4100, "account_retired");
      } catch {
        // ignore already closed sockets
      }
    }

    return jsonResponse({ ok: true, retired_ms: retiredMs }, 200);
  }

  private async handlePush(request: Request): Promise<Response> {
    if (this.isRetired()) {
      return jsonResponse({ error: "account_retired" }, 410);
    }
    let body: Uint8Array;
    try {
      body = await readBoundedBody(request, MAX_PUSH_BODY_BYTES);
    } catch (err) {
      if (err instanceof PayloadTooLargeError) {
        return jsonResponse({ error: "payload_too_large", detail: err.message }, 413);
      }
      return jsonResponse({ error: "invalid_body" }, 400);
    }

    let decoded;
    try {
      decoded = decodePushFrame(body);
    } catch (err) {
      if (err instanceof PayloadTooLargeError) {
        return jsonResponse({ error: "payload_too_large", detail: err.message }, 413);
      }
      if (err instanceof WireFormatError) {
        return jsonResponse({ error: "invalid_wire_frame", detail: err.message }, 400);
      }
      return jsonResponse({ error: "invalid_wire_frame" }, 400);
    }

    const quota = this.quotaBytes();
    const hardLimit = Math.floor(quota * 0.95);
    const highWaterThreshold = Math.floor(quota * 0.7);
    const totalPayloadBytes = decoded.batches.reduce((acc, b) => acc + b.payload.byteLength, 0);

    let retired = false;
    let quotaExceeded = false;
    let acked: Array<{ batch_id: string; server_seq: number }> = [];
    let headSeq = 0;
    let insertedAny = false;
    let approxStorageBytes = 0;

    this.ctx.storage.transactionSync(() => {
      if (this.isRetired()) {
        retired = true;
        return;
      }

      const now = Date.now();
      const pendingNew: Array<{ batchId: string; payload: Uint8Array }> = [];
      let pendingNewBytes = 0;

      // Resolve idempotent duplicates before counting new storage against quota.
      const existingSeqById = new Map<string, number>();
      for (const b of decoded.batches) {
        const existing = this.sql
          .exec("SELECT server_seq FROM batches WHERE batch_id = ?", b.batchId)
          .toArray();
        if (existing[0] && existing[0].server_seq !== undefined) {
          existingSeqById.set(b.batchId, Number(existing[0].server_seq));
        } else {
          pendingNew.push(b);
          pendingNewBytes += b.payload.byteLength;
        }
      }

      const currentSize = this.sql.databaseSize;
      if (pendingNew.length > 0 && currentSize + pendingNewBytes > hardLimit) {
        quotaExceeded = true;
        approxStorageBytes = currentSize;
        return;
      }

      acked = [];
      for (const b of decoded.batches) {
        const dup = existingSeqById.get(b.batchId);
        if (dup !== undefined) {
          acked.push({ batch_id: b.batchId, server_seq: dup });
          continue;
        }
        // Guard against duplicate batch_ids within the same push frame too.
        const again = this.sql
          .exec("SELECT server_seq FROM batches WHERE batch_id = ?", b.batchId)
          .toArray();
        if (again[0] && again[0].server_seq !== undefined) {
          acked.push({ batch_id: b.batchId, server_seq: Number(again[0].server_seq) });
          continue;
        }
        this.sql.exec(
          "INSERT INTO batches (batch_id, origin, created_ms, payload) VALUES (?, ?, ?, ?)",
          b.batchId,
          decoded.deviceId,
          now,
          b.payload,
        );
        const insertedRow = this.sql.exec("SELECT last_insert_rowid() AS seq").toArray();
        const seq = Number(insertedRow[0]?.seq ?? 0);
        acked.push({ batch_id: b.batchId, server_seq: seq });
        insertedAny = true;
      }

      headSeq = this.getHeadSeq();
      approxStorageBytes = this.sql.databaseSize;
    });

    if (retired) {
      return jsonResponse({ error: "account_retired" }, 410);
    }
    if (quotaExceeded) {
      return jsonResponse(
        {
          error: "storage_quota_exceeded",
          approx_storage_bytes: approxStorageBytes,
          quota_bytes: quota,
          attempted_bytes: totalPayloadBytes,
        },
        507,
      );
    }

    if (insertedAny) {
      const notify = JSON.stringify({
        type: "head",
        head_seq: headSeq,
        origin: decoded.deviceId,
      });
      for (const ws of this.ctx.getWebSockets()) {
        const att = ws.deserializeAttachment() as WsAttachment | null;
        if (att?.deviceId === decoded.deviceId) {
          continue;
        }
        try {
          ws.send(notify);
        } catch {
          try {
            ws.close(1011, "send_failed");
          } catch {
            // ignore
          }
        }
      }
    }

    return jsonResponse(
      {
        acked,
        head_seq: headSeq,
        approx_storage_bytes: approxStorageBytes,
        high_water: approxStorageBytes >= highWaterThreshold,
      },
      200,
    );
  }

  private handlePull(url: URL): Response {
    if (this.isRetired()) {
      return jsonResponse({ error: "account_retired" }, 410);
    }

    const sinceRaw = url.searchParams.get("since") ?? "0";
    const since = Number(sinceRaw);
    if (!Number.isSafeInteger(since) || since < 0) {
      return jsonResponse({ error: "invalid_since" }, 400);
    }
    const sinceBatchId = (url.searchParams.get("since_batch_id") ?? "").trim();

    const limitRaw = url.searchParams.get("limit");
    let limit = MAX_BATCHES_PER_PULL;
    if (limitRaw !== null) {
      const parsed = Number(limitRaw);
      if (!Number.isSafeInteger(parsed) || parsed < 1) {
        return jsonResponse({ error: "invalid_limit" }, 400);
      }
      limit = Math.min(parsed, MAX_BATCHES_PER_PULL);
    }

    const maxBytesRaw = url.searchParams.get("max_bytes");
    let maxBytes = MAX_PULL_BODY_BYTES;
    if (maxBytesRaw !== null) {
      const parsed = Number(maxBytesRaw);
      if (!Number.isSafeInteger(parsed) || parsed < 1) {
        return jsonResponse({ error: "invalid_max_bytes" }, 400);
      }
      maxBytes = Math.min(parsed, MAX_PULL_BODY_BYTES);
    }

    const headSeq = this.getHeadSeq();
    const minRetainedSeq = this.getMinRetainedSeq();
    const cont = this.checkContinuity(since, sinceBatchId, headSeq, minRetainedSeq);
    if (!cont.ok) {
      return jsonResponse(cont.body, cont.status);
    }

    const rawRows = this.sql
      .exec(
        "SELECT server_seq, batch_id, origin, payload FROM batches WHERE server_seq > ? ORDER BY server_seq ASC LIMIT ?",
        since,
        limit + 1,
      )
      .toArray();

    const selected: PullBatchRow[] = [];
    // Reserve ~256 bytes for the binary response header JSON.
    let usedBytes = 256;
    let truncatedByBytes = false;

    for (let i = 0; i < Math.min(rawRows.length, limit); i++) {
      const r = rawRows[i]!;
      const rawPayload: unknown = r.payload;
      const payload =
        rawPayload instanceof ArrayBuffer
          ? new Uint8Array(rawPayload)
          : rawPayload instanceof Uint8Array
            ? rawPayload
            : new Uint8Array(0);
      const rowWireBytes = 44 + payload.byteLength;
      // Always include at least 1 batch so a near-512 KiB batch never stalls pull!
      if (selected.length > 0 && usedBytes + rowWireBytes > maxBytes) {
        truncatedByBytes = true;
        break;
      }
      usedBytes += rowWireBytes;
      selected.push({
        serverSeq: Number(r.server_seq),
        batchId: String(r.batch_id),
        origin: String(r.origin),
        payload,
      });
    }

    const hasMore = truncatedByBytes || rawRows.length > limit;
    const last = selected[selected.length - 1];
    const nextCursor = last ? last.serverSeq : since;
    const nextBatchId = last ? last.batchId : sinceBatchId;
    const approxStorageBytes = this.sql.databaseSize;
    const highWater = approxStorageBytes >= Math.floor(this.quotaBytes() * 0.7);

    const frame = encodePullResponse(
      {
        next_cursor: nextCursor,
        next_batch_id: nextBatchId,
        head_seq: headSeq,
        has_more: hasMore,
        min_retained_seq: minRetainedSeq,
        approx_storage_bytes: approxStorageBytes,
        high_water: highWater,
        batch_count: selected.length,
      },
      selected,
    );

    return new Response(frame, {
      status: 200,
      headers: {
        "content-type": "application/octet-stream",
        "cache-control": "no-store",
      },
    });
  }

  private handleWebSocket(request: Request): Response {
    if (this.isRetired()) {
      return jsonResponse({ error: "account_retired" }, 410);
    }
    const upgrade = request.headers.get("upgrade");
    if (!upgrade || upgrade.toLowerCase() !== "websocket") {
      return jsonResponse({ error: "expected_websocket_upgrade" }, 426);
    }
    const pair = new WebSocketPair();
    const client = pair[0];
    const server = pair[1];
    this.ctx.acceptWebSocket(server);
    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message !== "string") {
      return;
    }
    let parsed: Record<string, unknown>;
    try {
      parsed = JSON.parse(message) as Record<string, unknown>;
    } catch {
      ws.send(JSON.stringify({ type: "error", error: "invalid_json" }));
      return;
    }
    if (parsed.type !== "hello") {
      ws.send(JSON.stringify({ type: "error", error: "unsupported_message_type" }));
      return;
    }

    const deviceId = typeof parsed.device_id === "string" ? parsed.device_id.trim() : "";
    if (!DEVICE_ID_RE.test(deviceId)) {
      ws.send(JSON.stringify({ type: "error", error: "invalid_device_id" }));
      ws.close(1008, "invalid_device_id");
      return;
    }

    if (this.isRetired()) {
      ws.send(JSON.stringify({ type: "account_retired" }));
      ws.close(4100, "account_retired");
      return;
    }

    // Close any stale sockets previously attached to the same deviceId.
    for (const existing of this.ctx.getWebSockets()) {
      if (existing === ws) continue;
      const att = existing.deserializeAttachment() as WsAttachment | null;
      if (att?.deviceId === deviceId) {
        try {
          existing.close(1000, "superseded");
        } catch {
          // ignore
        }
      }
    }

    ws.serializeAttachment({ deviceId } satisfies WsAttachment);

    const since = typeof parsed.since === "number" && Number.isSafeInteger(parsed.since) && parsed.since >= 0
      ? parsed.since
      : 0;
    const sinceBatchId = typeof parsed.since_batch_id === "string" ? parsed.since_batch_id.trim() : "";
    const headSeq = this.getHeadSeq();
    const minRetainedSeq = this.getMinRetainedSeq();
    const cont = this.checkContinuity(since, sinceBatchId, headSeq, minRetainedSeq);

    if (!cont.ok) {
      if (cont.status === 409) {
        ws.send(JSON.stringify({ type: "reset_required", head_seq: headSeq }));
      } else {
        ws.send(
          JSON.stringify({
            type: "snapshot_required",
            min_retained_seq: minRetainedSeq,
            head_seq: headSeq,
          }),
        );
      }
      return;
    }

    ws.send(JSON.stringify({ type: "head", head_seq: headSeq }));
  }

  async webSocketClose(ws: WebSocket, code: number, reason: string, _wasClean: boolean): Promise<void> {
    try {
      ws.close(code, reason);
    } catch {
      // ignore if already closed
    }
  }

  async webSocketError(ws: WebSocket, _error: unknown): Promise<void> {
    try {
      ws.close(1011, "socket_error");
    } catch {
      // ignore
    }
  }
}
