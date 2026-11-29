/**
 * Short-lived signed version URLs for the content origin (Story D10-2).
 *
 * Token: `v1.<keyEpoch>.<expiry>.<grantGeneration>.<hex hmac>`; the MAC covers the exact
 * coordinates `lawh-content/v1|tenant|project|page|version|expiry|epoch|audience|grant`
 * under the tenant's content key. A link is valid for at most four hours, only for the
 * exact (tenant, project, page, version), only for the configured audience and only while
 * the tenant's grant generation is unchanged (any membership/grant change revokes it).
 */

import { ctEqual, fromHex, mac, toHex } from "./crypto.js";

export const MAX_TTL_MS = 4 * 60 * 60 * 1000;
const TOKEN = /^v1\.(\d{1,10})\.(\d{1,16})\.(\d{1,16})\.([0-9a-f]{64})$/;
const ID = /^[a-z0-9_-]{1,64}$/;

export interface VersionCoordinates {
  readonly tenantId: string;
  readonly projectId: string;
  readonly pageId: string;
  readonly version: number;
}

export interface SignedVersionUrl {
  readonly path: string;
  readonly token: string;
  readonly expiresAt: number;
}

export function contentCanonical(c: VersionCoordinates, expiry: number, epoch: number, audience: string, grant: number): string {
  return `lawh-content/v1|${c.tenantId}|${c.projectId}|${c.pageId}|${c.version}|${expiry}|${epoch}|${audience}|${grant}`;
}

function validCoordinates(c: VersionCoordinates): boolean {
  return ID.test(c.tenantId) && ID.test(c.projectId) && ID.test(c.pageId) && Number.isSafeInteger(c.version) && c.version >= 1;
}

export function versionPath(c: VersionCoordinates, file = "index.html"): string {
  return `/v/${c.tenantId}/${c.projectId}/${c.pageId}/${c.version}/${file}`;
}

export interface SignOptions {
  readonly now: number;
  readonly ttlMs: number;
  readonly keyEpoch: number;
  readonly audience: string;
  readonly grantGeneration: number;
}

export async function signVersionUrl(contentKey: CryptoKey, c: VersionCoordinates, o: SignOptions): Promise<SignedVersionUrl> {
  if (!validCoordinates(c)) throw new RangeError("invalid version coordinates");
  if (!Number.isSafeInteger(o.ttlMs) || o.ttlMs < 1 || o.ttlMs > MAX_TTL_MS) throw new RangeError("signed URL lifetime is 1 ms ..= 4 h");
  const expiry = o.now + o.ttlMs;
  const sig = await mac(contentKey, [contentCanonical(c, expiry, o.keyEpoch, o.audience, o.grantGeneration)]);
  return { path: versionPath(c), token: `v1.${o.keyEpoch}.${expiry}.${o.grantGeneration}.${toHex(sig)}`, expiresAt: expiry };
}

export interface VerifyOptions {
  readonly now: number;
  readonly audience: string;
  /** The tenant's current grant generation. */
  readonly grantGeneration: number;
  /** Content key for an epoch, or `null` if the epoch is not (or no longer) accepted. */
  readonly keyFor: (epoch: number) => Promise<CryptoKey | null>;
}

/** Every failure collapses to `false` (the caller answers one uniform 404). */
export async function verifyVersionUrl(c: VersionCoordinates, token: string, o: VerifyOptions): Promise<boolean> {
  if (!validCoordinates(c)) return false;
  const m = TOKEN.exec(token);
  if (!m) return false;
  const epoch = Number(m[1]);
  const expiry = Number(m[2]);
  const grant = Number(m[3]);
  const given = fromHex(m[4] ?? "");
  if (!given || grant !== o.grantGeneration) return false;
  if (expiry <= o.now || expiry - o.now > MAX_TTL_MS) return false;
  const key = await o.keyFor(epoch);
  if (!key) return false;
  const expected = await mac(key, [contentCanonical(c, expiry, epoch, o.audience, grant)]);
  return ctEqual(expected, given);
}

/** Parses `/v/<tenant>/<project>/<page>/<version>/<file...>`; `null` for anything else. */
export function parseVersionPath(pathname: string): (VersionCoordinates & { readonly file: string }) | null {
  const m = /^\/v\/([a-z0-9_-]{1,64})\/([a-z0-9_-]{1,64})\/([a-z0-9_-]{1,64})\/([1-9]\d{0,9})\/(.+)$/.exec(pathname);
  if (!m) return null;
  const file = m[5] ?? "";
  if (file.split("/").some((s) => s === "" || s === "." || s === ".." || s.includes("\\")) || file.startsWith("_lawh/")) return null;
  return { tenantId: m[1] ?? "", projectId: m[2] ?? "", pageId: m[3] ?? "", version: Number(m[4]), file };
}
