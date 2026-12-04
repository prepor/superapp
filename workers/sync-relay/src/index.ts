/**
 * Cloudflare Worker entrypoint for the Superapp v2 E2EE Sync Relay.
 *
 * Security gates enforced BEFORE touching any Durable Object:
 * 1. Optional deployment gate (`RELAY_ACCESS_TOKEN` checked via `X-Superapp-Relay-Token`).
 * 2. Self-authenticating account routing: `Authorization: Bearer <auth_token>` must derive
 *    `hex(SHA-256("superapp-do-v1:" || auth_token)[0..16]) === :account_id` (constant-time).
 */

import { AccountSyncDO, SyncRelayEnv } from "./account_do";
import {
  ACCOUNT_ID_RE,
  WIRE_VERSION,
  constantTimeEqualStrings,
  deriveExpectedAccountId,
  jsonResponse,
} from "./wire";

export { AccountSyncDO };

export default {
  async fetch(request: Request, env: SyncRelayEnv): Promise<Response> {
    const url = new URL(request.url);

    if (url.pathname === "/v1/health" && request.method === "GET") {
      return jsonResponse({ ok: true, v: WIRE_VERSION }, 200);
    }

    const parts = url.pathname.split("/").filter(Boolean);
    if (parts.length < 3 || parts.length > 4 || parts[0] !== "v1" || parts[1] !== "accounts") {
      return jsonResponse({ error: "not_found" }, 404);
    }

    // Optional deployment-level quota gate (recommended for personal production deploys).
    const requiredRelayToken = env.RELAY_ACCESS_TOKEN?.trim() ?? "";
    if (requiredRelayToken.length > 0) {
      const providedRelayToken = request.headers.get("x-superapp-relay-token")?.trim() ?? "";
      if (!providedRelayToken) {
        return jsonResponse({ error: "missing_relay_token" }, 401);
      }
      const match = await constantTimeEqualStrings(providedRelayToken, requiredRelayToken);
      if (!match) {
        return jsonResponse({ error: "invalid_relay_token" }, 403);
      }
    }

    const accountId = parts[2]!;
    if (!ACCOUNT_ID_RE.test(accountId)) {
      return jsonResponse({ error: "invalid_account_id" }, 400);
    }

    // Self-authenticating Bearer token check (headers only, never URL query strings).
    const authHeader = request.headers.get("authorization") ?? "";
    const bearerMatch = /^Bearer\s+(\S+)$/i.exec(authHeader.trim());
    if (!bearerMatch || !bearerMatch[1]) {
      return jsonResponse({ error: "missing_authorization" }, 401);
    }
    const authToken = bearerMatch[1];
    const expectedAccountId = await deriveExpectedAccountId(authToken);
    const accountMatches = await constantTimeEqualStrings(expectedAccountId, accountId);
    if (!accountMatches) {
      return jsonResponse({ error: "account_auth_mismatch" }, 403);
    }

    const doId = env.ACCOUNT_SYNC.idFromName(accountId);
    const stub = env.ACCOUNT_SYNC.get(doId);
    return stub.fetch(request);
  },
} satisfies ExportedHandler<SyncRelayEnv>;
