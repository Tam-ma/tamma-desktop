import { deriveTenantKey, hmacKey } from "@tamma/lawh-viewer";

import { seedBytes } from "./session.js";

/** Per-tenant content signing key (HKDF purpose `lawh/v1/contentKey`, same as Rust). */
export async function contentKey(seedHex: string, tenantId: string, epoch: number): Promise<CryptoKey> {
  return hmacKey(await deriveTenantKey(seedBytes(seedHex), tenantId, epoch, "lawh/v1/contentKey"));
}
