# Superapp v2 — E2EE Sync Relay (`workers/sync-relay`)

Zero-knowledge end-to-end encrypted store-and-forward sync relay running on **Cloudflare Workers + SQLite Durable Objects** (`AccountSyncDO`). See [docs/SYNC_SPEC.md](../../docs/SYNC_SPEC.md) for full protocol, cryptography, and capacity guarantees.

## Local Verification

```bash
cd workers/sync-relay
npm install
npm run typecheck
npm test
```

## Production Deploy

```bash
cd workers/sync-relay
# Recommended: gate your public Worker URL against third-party quota abuse
npx wrangler secret put RELAY_ACCESS_TOKEN
npx wrangler deploy
```

On a Paid Workers plan (10 GiB DO SQLite limit), set `DO_STORAGE_QUOTA_BYTES = "10737418240"` in `wrangler.toml`.
