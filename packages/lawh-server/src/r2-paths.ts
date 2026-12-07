/**
 * Strict per-tenant R2 layout: `tenants/<tenantId>/blobs/<sha256>/<ulid>`. Every object is
 * written under a fresh ULID, so identical bytes in two tenants (or two uploads) are never
 * shared: there is no cross-tenant dedup and no content-addressed probing.
 */

import type { R2BucketLike, R2ObjectBodyLike } from "./runtime.js";

const TENANT = /^[a-z0-9_-]{1,64}$/;
const SHA = /^[0-9a-f]{64}$/;
const ULID = /^[0-9a-hjkmnp-tv-z]{26}$/;

export class R2PathError extends Error {
  constructor() {
    super("R2 key outside the tenant prefix");
    this.name = "R2PathError";
  }
}

export function blobKey(tenantId: string, sha256: string, oid: string): string {
  if (!TENANT.test(tenantId) || !SHA.test(sha256) || !ULID.test(oid)) throw new R2PathError();
  return `tenants/${tenantId}/blobs/${sha256}/${oid}`;
}

/** True only for an exact blob key inside `tenantId`'s prefix. */
export function isTenantBlobKey(tenantId: string, key: string): boolean {
  const parts = key.split("/");
  return (
    TENANT.test(tenantId) &&
    parts.length === 5 &&
    parts[0] === "tenants" &&
    parts[1] === tenantId &&
    parts[2] === "blobs" &&
    SHA.test(parts[3] ?? "") &&
    ULID.test(parts[4] ?? "")
  );
}

/** A bucket view that can only touch one tenant's objects. */
export class ScopedBucket {
  constructor(
    private readonly bucket: R2BucketLike,
    readonly tenantId: string,
  ) {
    if (!TENANT.test(tenantId)) throw new R2PathError();
  }

  private check(key: string): string {
    if (!isTenantBlobKey(this.tenantId, key)) throw new R2PathError();
    return key;
  }

  async get(key: string): Promise<R2ObjectBodyLike | null> {
    return this.bucket.get(this.check(key));
  }

  async put(key: string, bytes: ArrayBuffer): Promise<void> {
    await this.bucket.put(this.check(key), bytes);
  }

  async delete(key: string): Promise<void> {
    await this.bucket.delete(this.check(key));
  }

  /** Every blob key of the tenant (follows the list cursor until the listing is complete). */
  async list(): Promise<string[]> {
    const prefix = `tenants/${this.tenantId}/blobs/`;
    const keys: string[] = [];
    let cursor: string | undefined;
    for (;;) {
      const out = await this.bucket.list(cursor === undefined ? { prefix } : { prefix, cursor });
      for (const o of out.objects) if (isTenantBlobKey(this.tenantId, o.key)) keys.push(o.key);
      if (!out.truncated || !out.cursor) return keys;
      cursor = out.cursor;
    }
  }
}
