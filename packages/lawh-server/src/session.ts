/**
 * App sessions: `b64url(claims).b64url(mac)` where the MAC key is derived per tenant, so a
 * session minted for tenant A can never verify against tenant B. Issued by the deployment's
 * sign-in front (out of scope here) through `issueSession`.
 */

import { b64url, deriveTenantKey, fromB64url, fromHex, hmacKey, mac, ctEqual, toHex, utf8 } from "@tamma/lawh-viewer";

export interface Session {
  readonly account: string;
  readonly tenantId: string;
  readonly expiresAt: number;
}

const ACCOUNT = /^[a-z0-9_.-]{1,64}$/;
const TENANT = /^[a-z0-9_-]{1,64}$/;

export function seedBytes(seedHex: string): Uint8Array {
  const seed = fromHex(seedHex.trim().toLowerCase());
  if (!seed || seed.byteLength !== 32) throw new Error("LAWH_SEED_HEX must be 32 bytes of hex");
  return seed;
}

async function sessionKey(seedHex: string, tenantId: string): Promise<CryptoKey> {
  return hmacKey(await deriveTenantKey(seedBytes(seedHex), tenantId, 0, "lawh/v1/pepper"));
}

export async function issueSession(seedHex: string, s: Session): Promise<string> {
  if (!ACCOUNT.test(s.account) || !TENANT.test(s.tenantId)) throw new RangeError("invalid session subject");
  const body = utf8(JSON.stringify({ a: s.account, t: s.tenantId, e: s.expiresAt }));
  const sig = await mac(await sessionKey(seedHex, s.tenantId), ["lawh-session/v1", body]);
  return `${b64url(body)}.${b64url(sig)}`;
}

export async function verifySession(seedHex: string, token: string | null, now: number): Promise<Session | null> {
  if (!token) return null;
  const [bodyPart, sigPart, extra] = token.split(".");
  if (!bodyPart || !sigPart || extra !== undefined || token.length > 1024) return null;
  const body = fromB64url(bodyPart);
  const sig = fromB64url(sigPart);
  if (!body || !sig) return null;
  let claims: { a?: unknown; t?: unknown; e?: unknown };
  try {
    claims = JSON.parse(new TextDecoder().decode(body)) as typeof claims;
  } catch {
    return null;
  }
  if (typeof claims.a !== "string" || typeof claims.t !== "string" || typeof claims.e !== "number") return null;
  if (!ACCOUNT.test(claims.a) || !TENANT.test(claims.t) || claims.e <= now) return null;
  const expected = await mac(await sessionKey(seedHex, claims.t), ["lawh-session/v1", body]);
  if (!ctEqual(expected, sig)) return null;
  return { account: claims.a, tenantId: claims.t, expiresAt: claims.e };
}

export function bearer(request: Request): string | null {
  const h = request.headers.get("authorization");
  return h && h.startsWith("Bearer ") ? h.slice(7) : null;
}

/** Browser session cookie: host-only, HTTPS-only, never readable by script. */
export const SESSION_COOKIE = "__Host-lawh_session";
/** Browser sessions last 12 hours; sign in again from Tamma Desktop after that. */
export const WEB_SESSION_TTL_MS = 12 * 60 * 60 * 1000;

export function readCookie(request: Request, name: string): string | null {
  const header = request.headers.get("cookie");
  if (!header) return null;
  for (const part of header.split(";")) {
    const [k, ...rest] = part.trim().split("=");
    if (k === name) return rest.join("=") || null;
  }
  return null;
}

export function sessionCookie(token: string, maxAgeMs: number): string {
  return `${SESSION_COOKIE}=${token}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=${Math.floor(maxAgeMs / 1000)}`;
}

export function clearSessionCookie(): string {
  return `${SESSION_COOKIE}=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0`;
}

/** Per-session form token: a digest of the HttpOnly session value, which script never sees. */
export async function csrfToken(sessionToken: string): Promise<string> {
  return toHex(new Uint8Array(await crypto.subtle.digest("SHA-256", utf8(`lawh-csrf/v1|${sessionToken}`)))).slice(0, 48);
}
