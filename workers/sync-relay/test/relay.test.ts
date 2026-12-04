import { describe, expect, it, vi } from "vitest";
import { SELF, env, runInDurableObject } from "cloudflare:test";
import type { AccountSyncDO, SyncRelayEnv } from "../src/account_do";
import {
  MAX_BATCH_PAYLOAD_BYTES,
  MAX_PUSH_BODY_BYTES,
  decodePullResponse,
  deriveExpectedAccountId,
  encodePushFrame,
} from "../src/wire";

const DEV_A = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DEV_B = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

function fakeEnvelope(seed: number, size = 64): Uint8Array {
  const out = new Uint8Array(size);
  out[0] = 1; // envelope_version = 1
  for (let i = 1; i < size; i++) {
    out[i] = (seed + i * 31) & 0xff;
  }
  return out;
}

function fakeUuid(n: number): string {
  const hex = n.toString(16).padStart(12, "0");
  return `019b8a1c-7f2a-7c30-8a1b-${hex}`;
}

async function makeAccount(tag: string): Promise<{
  authToken: string;
  adminToken: string;
  accountId: string;
  authHeaders: Record<string, string>;
}> {
  const authToken = `auth-token-${tag}-${Math.random().toString(36).slice(2)}`;
  const adminToken = `admin-token-${tag}-${Math.random().toString(36).slice(2)}`;
  const accountId = await deriveExpectedAccountId(authToken);
  return {
    authToken,
    adminToken,
    accountId,
    authHeaders: { authorization: `Bearer ${authToken}` },
  };
}

describe("Superapp v2 E2EE Sync Relay (Cloudflare Worker + SQLite DO)", () => {
  it("responds to /v1/health and enforces self-authenticating account binding", async () => {
    const health = await SELF.fetch("https://sync.test/v1/health");
    expect(health.status).toBe(200);
    expect(await health.json()).toEqual({ ok: true, v: 1 });

    const acc = await makeAccount("auth");
    // Missing Authorization -> 401
    const noAuth = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/pull?since=0`);
    expect(noAuth.status).toBe(401);

    // Wrong Bearer token for accountId -> 403
    const wrongAuth = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/pull?since=0`, {
      headers: { authorization: "Bearer completely-different-token" },
    });
    expect(wrongAuth.status).toBe(403);

    // Valid Bearer token -> 200 empty pull
    const ok = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/pull?since=0`, {
      headers: acc.authHeaders,
    });
    expect(ok.status).toBe(200);
    const decoded = decodePullResponse(new Uint8Array(await ok.arrayBuffer()));
    expect(decoded.header.head_seq).toBe(0);
    expect(decoded.header.has_more).toBe(false);
    expect(decoded.rows).toHaveLength(0);
  });

  it("enforces optional RELAY_ACCESS_TOKEN deployment gate when configured", async () => {
    const acc = await makeAccount("relay-gate");
    // Call Worker directly with a custom env containing RELAY_ACCESS_TOKEN
    const worker = (await import("../src/index")).default;
    const gatedEnv: SyncRelayEnv = {
      ...(env as unknown as SyncRelayEnv),
      RELAY_ACCESS_TOKEN: "secret-deploy-gate-42",
    };

    const missing = await worker.fetch(
      new Request(`https://sync.test/v1/accounts/${acc.accountId}/pull?since=0`, {
        headers: acc.authHeaders,
      }),
      gatedEnv,
    );
    expect(missing.status).toBe(401);

    const wrong = await worker.fetch(
      new Request(`https://sync.test/v1/accounts/${acc.accountId}/pull?since=0`, {
        headers: { ...acc.authHeaders, "x-superapp-relay-token": "wrong" },
      }),
      gatedEnv,
    );
    expect(wrong.status).toBe(403);

    const good = await worker.fetch(
      new Request(`https://sync.test/v1/accounts/${acc.accountId}/pull?since=0`, {
        headers: { ...acc.authHeaders, "x-superapp-relay-token": "secret-deploy-gate-42" },
      }),
      gatedEnv,
    );
    expect(good.status).toBe(200);
  });

  it("handles idempotent binary push, ordered paginated pull (always >=1 batch), and size caps", async () => {
    const acc = await makeAccount("push-pull");
    const b1 = fakeUuid(1);
    const b2 = fakeUuid(2);
    const p1 = fakeEnvelope(1, 128);
    const p2 = fakeEnvelope(2, 200);

    const pushBody = encodePushFrame(DEV_A, [
      { batchId: b1, payload: p1 },
      { batchId: b2, payload: p2 },
    ]);

    const r1 = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/push`, {
      method: "POST",
      headers: { ...acc.authHeaders, "content-type": "application/octet-stream" },
      body: pushBody,
    });
    expect(r1.status).toBe(200);
    const j1 = (await r1.json()) as { acked: Array<{ batch_id: string; server_seq: number }>; head_seq: number };
    expect(j1.head_seq).toBe(2);
    expect(j1.acked).toEqual([
      { batch_id: b1, server_seq: 1 },
      { batch_id: b2, server_seq: 2 },
    ]);

    // Retrying the exact same push is 100% idempotent (same server_seqs, no duplicates!).
    const rDup = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/push`, {
      method: "POST",
      headers: { ...acc.authHeaders, "content-type": "application/octet-stream" },
      body: pushBody,
    });
    expect(rDup.status).toBe(200);
    const jDup = (await rDup.json()) as { acked: Array<{ batch_id: string; server_seq: number }>; head_seq: number };
    expect(jDup.head_seq).toBe(2);
    expect(jDup.acked).toEqual(j1.acked);

    // Pull with tiny max_bytes=10 STILL returns >=1 batch (never stalls!).
    const pull1 = await SELF.fetch(
      `https://sync.test/v1/accounts/${acc.accountId}/pull?since=0&max_bytes=10`,
      { headers: acc.authHeaders },
    );
    expect(pull1.status).toBe(200);
    const d1 = decodePullResponse(new Uint8Array(await pull1.arrayBuffer()));
    expect(d1.rows).toHaveLength(1);
    expect(d1.rows[0]!.batchId).toBe(b1);
    expect(d1.rows[0]!.origin).toBe(DEV_A);
    expect(d1.rows[0]!.payload).toEqual(p1);
    expect(d1.header.has_more).toBe(true);
    expect(d1.header.next_cursor).toBe(1);
    expect(d1.header.next_batch_id).toBe(b1);

    // Second page pulls batch 2 cleanly using (next_cursor, next_batch_id).
    const pull2 = await SELF.fetch(
      `https://sync.test/v1/accounts/${acc.accountId}/pull?since=${d1.header.next_cursor}&since_batch_id=${d1.header.next_batch_id}`,
      { headers: acc.authHeaders },
    );
    expect(pull2.status).toBe(200);
    const d2 = decodePullResponse(new Uint8Array(await pull2.arrayBuffer()));
    expect(d2.rows).toHaveLength(1);
    expect(d2.rows[0]!.batchId).toBe(b2);
    expect(d2.rows[0]!.payload).toEqual(p2);
    expect(d2.header.has_more).toBe(false);

    // Reject single batch payload > 512 KiB with 413
    const oversizedBatch = encodePushFrame(DEV_A, [
      { batchId: fakeUuid(99), payload: fakeEnvelope(9, MAX_BATCH_PAYLOAD_BYTES + 1) },
    ]);
    const rTooBig = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/push`, {
      method: "POST",
      headers: acc.authHeaders,
      body: oversizedBatch,
    });
    expect(rTooBig.status).toBe(413);

    // Reject aggregate body > 2 MiB with 413
    const over2Mib = new Uint8Array(MAX_PUSH_BODY_BYTES + 16);
    const rOverAgg = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/push`, {
      method: "POST",
      headers: acc.authHeaders,
      body: over2Mib,
    });
    expect(rOverAgg.status).toBe(413);
  });

  it("enforces continuity checks (409) when cursor is ahead of head or batch_id mismatches", async () => {
    const acc = await makeAccount("continuity");
    const b1 = fakeUuid(10);
    await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/push`, {
      method: "POST",
      headers: acc.authHeaders,
      body: encodePushFrame(DEV_A, [{ batchId: b1, payload: fakeEnvelope(10) }]),
    });

    // Cursor ahead of head (e.g. DO PITR rollback) -> 409
    const ahead = await SELF.fetch(
      `https://sync.test/v1/accounts/${acc.accountId}/pull?since=5&since_batch_id=${fakeUuid(5)}`,
      { headers: acc.authHeaders },
    );
    expect(ahead.status).toBe(409);
    expect(await ahead.json()).toEqual({ error: "cursor_diverged", head_seq: 1 });

    // Cursor at seq=1 with mismatched batch_id -> 409
    const mismatch = await SELF.fetch(
      `https://sync.test/v1/accounts/${acc.accountId}/pull?since=1&since_batch_id=${fakeUuid(999)}`,
      { headers: acc.authHeaders },
    );
    expect(mismatch.status).toBe(409);
    expect(await mismatch.json()).toEqual({ error: "cursor_diverged", head_seq: 1 });
  });

  it("enforces immutable keycheck, separate admin token, and permanent 410 account_retired on DELETE", async () => {
    const acc = await makeAccount("keycheck-retire");
    const sentinel = fakeEnvelope(77, 64);

    // Initially 404
    const get0 = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/keycheck`, {
      headers: acc.authHeaders,
    });
    expect(get0.status).toBe(404);

    // PUT without admin token -> 401
    const putNoAdmin = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/keycheck`, {
      method: "PUT",
      headers: acc.authHeaders,
      body: sentinel,
    });
    expect(putNoAdmin.status).toBe(401);

    // PUT with admin token -> 200
    const putOk = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/keycheck`, {
      method: "PUT",
      headers: { ...acc.authHeaders, "x-superapp-admin-token": acc.adminToken },
      body: sentinel,
    });
    expect(putOk.status).toBe(200);

    // Idempotent PUT with exact same admin token & sentinel -> 200
    const putSame = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/keycheck`, {
      method: "PUT",
      headers: { ...acc.authHeaders, "x-superapp-admin-token": acc.adminToken },
      body: sentinel,
    });
    expect(putSame.status).toBe(200);

    // Overwriting sentinel with different bytes -> 409 immutable_keycheck
    const putMutate = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/keycheck`, {
      method: "PUT",
      headers: { ...acc.authHeaders, "x-superapp-admin-token": acc.adminToken },
      body: fakeEnvelope(88, 64),
    });
    expect(putMutate.status).toBe(409);

    // GET returns exact sentinel
    const get1 = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/keycheck`, {
      headers: acc.authHeaders,
    });
    expect(get1.status).toBe(200);
    expect(new Uint8Array(await get1.arrayBuffer())).toEqual(sentinel);

    // DELETE on an uninitialized DO (no admin_token_sha256 stored yet) -> 404 account_not_initialized
    // (must NEVER accept/pin an arbitrary admin token to retire an uninitialized account!).
    const uninitAcc = await makeAccount("uninit-del");
    const delUninit = await SELF.fetch(`https://sync.test/v1/accounts/${uninitAcc.accountId}`, {
      method: "DELETE",
      headers: { ...uninitAcc.authHeaders, "x-superapp-admin-token": uninitAcc.adminToken },
    });
    expect(delUninit.status).toBe(404);
    expect(await delUninit.json()).toEqual({ error: "account_not_initialized" });

    // DELETE with wrong admin token -> 403
    const delWrong = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}`, {
      method: "DELETE",
      headers: { ...acc.authHeaders, "x-superapp-admin-token": "wrong-admin" },
    });
    expect(delWrong.status).toBe(403);

    // DELETE with right admin token -> 200 & sets permanent retired_ms tombstone
    const delOk = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}`, {
      method: "DELETE",
      headers: { ...acc.authHeaders, "x-superapp-admin-token": acc.adminToken },
    });
    expect(delOk.status).toBe(200);

    // Every subsequent endpoint returns 410 account_retired (cannot resurrect via 409!)
    for (const [method, suffix, body] of [
      ["GET", "/pull?since=0", undefined],
      ["POST", "/push", encodePushFrame(DEV_A, [{ batchId: fakeUuid(1), payload: fakeEnvelope(1) }])],
      ["GET", "/keycheck", undefined],
      ["PUT", "/keycheck", sentinel],
    ] as const) {
      const resp = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}${suffix}`, {
        method,
        headers: { ...acc.authHeaders, "x-superapp-admin-token": acc.adminToken },
        body,
      });
      expect(resp.status).toBe(410);
      expect(await resp.json()).toEqual({ error: "account_retired" });
    }
  });

  it("enforces 507 storage quota cap when DO_STORAGE_QUOTA_BYTES is exceeded", async () => {
    const acc = await makeAccount("quota");
    const baseEnv = env as unknown as SyncRelayEnv;
    const stub = baseEnv.ACCOUNT_SYNC.get(baseEnv.ACCOUNT_SYNC.idFromName(acc.accountId));
    // Verify DO enforces quota cap against `this.env.DO_STORAGE_QUOTA_BYTES` inside the DO instance.
    const resp = await runInDurableObject(stub, async (instance: AccountSyncDO) => {
      Object.defineProperty(instance, "env", {
        value: { ...baseEnv, DO_STORAGE_QUOTA_BYTES: "4096" },
        configurable: true,
      });
      return instance.fetch(
        new Request(`https://sync.test/v1/accounts/${acc.accountId}/push`, {
          method: "POST",
          headers: acc.authHeaders,
          body: encodePushFrame(DEV_A, [{ batchId: fakeUuid(55), payload: fakeEnvelope(5, 10_000) }]),
        }),
      );
    });
    expect(resp.status).toBe(507);
    const body = (await resp.json()) as { error: string };
    expect(body.error).toBe("storage_quota_exceeded");
  });

  it("distinguishes 410 snapshot_required (retention) from 410 account_retired and signals WS reset_required", async () => {
    const acc = await makeAccount("retention");
    const baseEnv = env as unknown as SyncRelayEnv;
    const b1 = fakeUuid(301);
    const b2 = fakeUuid(302);
    await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/push`, {
      method: "POST",
      headers: acc.authHeaders,
      body: encodePushFrame(DEV_A, [
        { batchId: b1, payload: fakeEnvelope(1) },
        { batchId: b2, payload: fakeEnvelope(2) },
      ]),
    });

    // Simulate M5 retention advancing min_retained_seq to 3 inside the DO
    const stub = baseEnv.ACCOUNT_SYNC.get(baseEnv.ACCOUNT_SYNC.idFromName(acc.accountId));
    await runInDurableObject(stub, async (_instance, state) => {
      state.storage.sql.exec(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('min_retained_seq', ?)",
        new TextEncoder().encode("3"),
      );
    });

    const pullRes = await SELF.fetch(
      `https://sync.test/v1/accounts/${acc.accountId}/pull?since=0`,
      { headers: acc.authHeaders },
    );
    expect(pullRes.status).toBe(410);
    expect(await pullRes.json()).toEqual({
      error: "snapshot_required",
      min_retained_seq: 3,
      head_seq: 2,
    });

    // WS hello with cursor ahead of head gets reset_required
    const acc2 = await makeAccount("ws-reset");
    const wsResp = await SELF.fetch(`https://sync.test/v1/accounts/${acc2.accountId}/ws`, {
      headers: { ...acc2.authHeaders, upgrade: "websocket" },
    });
    const ws = wsResp.webSocket!;
    ws.accept();
    const msgs: string[] = [];
    ws.addEventListener("message", (ev: MessageEvent) => {
      if (typeof ev.data === "string") msgs.push(ev.data);
    });
    ws.send(JSON.stringify({ type: "hello", device_id: DEV_A, since: 9, since_batch_id: fakeUuid(9) }));
    await vi.waitFor(() => expect(msgs.length).toBeGreaterThanOrEqual(1));
    expect(JSON.parse(msgs[0]!)).toEqual({ type: "reset_required", head_seq: 0 });
    ws.close(1000, "done");
  });

  it("broadcasts WS Hibernation head notifications to peers (not sender), handles ping/pong, and replaces stale sockets", async () => {
    const acc = await makeAccount("ws");

    // Connect Device B
    const wsRespB = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/ws`, {
      headers: { ...acc.authHeaders, upgrade: "websocket" },
    });
    expect(wsRespB.status).toBe(101);
    const wsB = wsRespB.webSocket!;
    wsB.accept();

    const recvB: string[] = [];
    wsB.addEventListener("message", (ev: MessageEvent) => {
      if (typeof ev.data === "string") recvB.push(ev.data);
    });

    wsB.send(JSON.stringify({ type: "hello", device_id: DEV_B, since: 0, since_batch_id: "" }));
    await vi.waitFor(() => expect(recvB.length).toBeGreaterThanOrEqual(1));
    expect(JSON.parse(recvB[0]!)).toEqual({ type: "head", head_seq: 0 });

    // Auto-response ping -> pong without error
    wsB.send("ping");
    await vi.waitFor(() => expect(recvB).toContain("pong"));

    // Connect Device A as well
    const wsRespA = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/ws`, {
      headers: { ...acc.authHeaders, upgrade: "websocket" },
    });
    const wsA = wsRespA.webSocket!;
    wsA.accept();
    const recvA: string[] = [];
    wsA.addEventListener("message", (ev: MessageEvent) => {
      if (typeof ev.data === "string") recvA.push(ev.data);
    });
    wsA.send(JSON.stringify({ type: "hello", device_id: DEV_A, since: 0, since_batch_id: "" }));
    await vi.waitFor(() => expect(recvA.length).toBeGreaterThanOrEqual(1));

    // Device A pushes -> Device B receives { type: "head", head_seq: 1, origin: DEV_A }, Device A does NOT!
    const pushRes = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/push`, {
      method: "POST",
      headers: acc.authHeaders,
      body: encodePushFrame(DEV_A, [{ batchId: fakeUuid(200), payload: fakeEnvelope(20) }]),
    });
    expect(pushRes.status).toBe(200);

    await vi.waitFor(() =>
      expect(recvB.some((m) => m.includes('"head_seq":1') && m.includes(DEV_A))).toBe(true),
    );
    expect(recvA.some((m) => m.includes('"head_seq":1'))).toBe(false);

    // Reconnecting a second socket for DEV_B closes the stale socket
    let staleClosed = false;
    wsB.addEventListener("close", () => {
      staleClosed = true;
    });
    const wsRespB2 = await SELF.fetch(`https://sync.test/v1/accounts/${acc.accountId}/ws`, {
      headers: { ...acc.authHeaders, upgrade: "websocket" },
    });
    const wsB2 = wsRespB2.webSocket!;
    wsB2.accept();
    wsB2.send(JSON.stringify({ type: "hello", device_id: DEV_B, since: 0, since_batch_id: "" }));
    await vi.waitFor(() => expect(staleClosed).toBe(true));

    wsA.close(1000, "done");
    wsB2.close(1000, "done");
  });
});
