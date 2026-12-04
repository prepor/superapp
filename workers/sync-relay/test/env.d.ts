import type { SyncRelayEnv } from "../src/account_do";

declare module "cloudflare:test" {
  interface ProvidedEnv extends SyncRelayEnv {}
}
