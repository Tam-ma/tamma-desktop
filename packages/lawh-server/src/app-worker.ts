/**
 * App-origin Worker: authenticated JSON API for humans and the live socket entry point. It
 * owns no state: every call goes to the tenant's SQLite Durable Object, blobs go to R2 under
 * the tenant prefix, and live connections go to the (tenant, project) live object.
 *
 *   GET  /api/t/:tenant/p/:project/pages/:page                       page, decisions, comments
 *   POST /api/t/:tenant/p/:project/pages/:page/versions              publish (manager+)
 *   POST /api/t/:tenant/p/:project/pages/:page/answers               CAS answer (decider+)
 *   POST /api/t/:tenant/p/:project/pages/:page/comments              comment (commenter+)
 *   POST /api/t/:tenant/p/:project/pages/:page/content-url           signed content URL (≤ 4 h)
 *   POST /api/t/:tenant/members                                      grant change (admin+) → fence
 *   GET  /api/t/:tenant/p/:project/live                              live socket (viewer+)
 *   GET  /api/me                                                     Seat sign-in: workspace tenant (auto-provisioned)
 *   GET  /api/t/:tenant/events?after=N                               monotonic change feed (viewer+)
 *   GET  /api/t/:tenant/live                                         tenant feed socket: `{type:"hint",seq}`
 *   POST /api/t/:tenant/handoff                                      one-time browser sign-in link (Seat only)
 *   GET  /api/t/:tenant/export                                       everything the workspace holds, files inlined (viewer+)
 *   DELETE /api/t/:tenant                                            hard-delete the workspace: rows + R2 blobs (admin+)
 *   DELETE /api/t/:tenant/account                                    hard-delete the caller's own data in the workspace
 *   POST /internal/erase  {tenantId, account?}                       account-erasure hook (Bearer LAWH_ERASURE_TOKEN)
 *
 * Web UI (server-rendered, no script; HttpOnly `__Host-` session cookie):
 *   GET  /  ·  /auth/handoff?code=  ·  POST /auth/sign-out
 *   GET  /t/:tenant/inbox  ·  GET /t/:tenant/p/:project/pages/:page
 *   POST /t/:tenant/p/:project/pages/:page/answer | /comment          (exact Origin + CSRF form token)
 *
 * Callers sign in with their Tamma account: Tamma Desktop sends its Seat JWT plus a DPoP proof
 * (`seat-auth.ts`); the first verified seat of a workspace provisions its tenant. Browsers get
 * a 12-hour cookie session from a one-time handoff code minted by Desktop.
 *
 * Unknown and unauthorized resources share one 404. Human writes need the exact app Origin
 * plus same-origin fetch metadata.
 */

import { b64url, ctEqual, MAX_TTL_MS, signVersionUrl, utf8 } from "@tamma/lawh-viewer";

import { contentNotFound, fail, json, readJson } from "./http.js";
import { ID, newId, ulid } from "./ids.js";
import { contentKey } from "./keys.js";
import { INTERNAL, LiveDO, liveObjectName } from "./live-do.js";
import { checkManifest, type IncomingFile } from "./manifest.js";
import { humanWriteAllowed, isWrite } from "./origin.js";
import { blobKey, ScopedBucket } from "./r2-paths.js";
import { euStub, type LawhEnv } from "./runtime.js";
import { DPOP_WINDOW_MS, looksLikeJwt, seatKeys, verifySeat, type FetchLike } from "./seat-auth.js";
import { bearer, clearSessionCookie, csrfToken, issueSession, readCookie, SESSION_COOKIE, sessionCookie, verifySession, WEB_SESSION_TTL_MS } from "./session.js";
import { CSS, CSS_PATH, htmlResponse, inboxPage, noticeText, pageHref, pageView, readForm, signInPage, type InboxPage, type WebComment, type WebDecision } from "./web.js";
import { decisionTexts, INTERNAL_TENANT, secretReason, TenantDO } from "./tenant-do.js";

export { LiveDO, TenantDO };

const ROUTE = /^\/api\/t\/([a-z0-9_-]{1,64})(?:\/p\/([a-z0-9_-]{1,64})(?:\/(live)|\/pages\/([a-z0-9_-]{1,64})(?:\/(versions|answers|comments|content-url))?))?(?:\/(members))?$/;
const MAX_PUBLISH_BODY = 140 * 1024 * 1024;

export interface AppOptions {
  readonly now: number;
  /** Fetches the Tamma seat key set (tests inject a fake; production uses `fetch`). */
  readonly fetchKeys?: FetchLike;
}

async function tenantCall(env: LawhEnv, tenantId: string, body: Record<string, unknown>): Promise<Response> {
  const stub = euStub(env.TENANT_DO, tenantId);
  return stub.fetch(
    new Request("https://tenant.internal/op", {
      method: "POST",
      headers: { [INTERNAL_TENANT]: tenantId, "content-type": "application/json" },
      body: JSON.stringify(body),
    }),
  );
}

async function liveCall(env: LawhEnv, tenantId: string, projectId: string, path: string, init: RequestInit & { headers?: Record<string, string> }): Promise<Response> {
  const stub = euStub(env.LIVE_DO, liveObjectName(tenantId, projectId));
  return stub.fetch(
    new Request(`https://live.internal${path}`, {
      ...init,
      headers: { ...(init.headers ?? {}), [INTERNAL.tenant]: tenantId, [INTERNAL.project]: projectId },
    }),
  );
}

function decodeBase64(s: string): Uint8Array | null {
  try {
    const bin = atob(s);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i += 1) out[i] = bin.charCodeAt(i);
    return out;
  } catch {
    return null;
  }
}

/** Provisions a tenant (ops tooling; never routed publicly). */
export async function provisionTenant(env: LawhEnv, tenantId: string, owner: string): Promise<Response> {
  if (!ID.test(tenantId)) return fail("BAD_REQUEST");
  return tenantCall(env, tenantId, { op: "provision", owner });
}

async function reconcileAbortedPublish(
  env: LawhEnv,
  tenantId: string,
  publishId: string,
  written: readonly string[],
): Promise<string[]> {
  if (written.length === 0) return [];
  try {
    const res = await tenantCall(env, tenantId, { op: "abort_publish", publishId, keys: written });
    if (!res.ok) return [];
    const data = (await res.json()) as { keys?: unknown };
    if (!Array.isArray(data.keys)) return [];
    const allowed = new Set(written);
    return data.keys.filter((k): k is string => typeof k === "string" && allowed.has(k));
  } catch {
    // Still unable to confirm commit state or fence publishId: preserve blobs rather than risk deleting committed data.
    return [];
  }
}

async function deleteUncommittedBlobs(
  env: LawhEnv,
  tenantId: string,
  bucket: ScopedBucket,
  keys: readonly string[],
  unwrittenKeys: readonly string[] = [],
): Promise<void> {
  if (keys.length === 0 && unwrittenKeys.length === 0) return;
  const results = await Promise.allSettled(keys.map((key) => bucket.delete(key)));
  const succeeded: string[] = [...unwrittenKeys];
  const failed: string[] = [];
  for (let i = 0; i < keys.length; i += 1) {
    if (results[i]?.status === "fulfilled") succeeded.push(keys[i]!);
    else failed.push(keys[i]!);
  }
  if (succeeded.length > 0) {
    try {
      await tenantCall(env, tenantId, { op: "ack_blob_deletes", keys: succeeded });
    } catch {
      // Best-effort ack: R2 delete is idempotent, so a later sweep can safely re-delete and ack.
    }
  }
  if (failed.length > 0) {
    try {
      await tenantCall(env, tenantId, { op: "enqueue_blob_deletes", keys: failed });
    } catch {
      // Best-effort enqueue: pre-registered keys remain durable in pending_blob_deletes.
    }
  }
}

/** Retries deleting any confirmed-uncommitted staged blobs whose earlier R2 delete failed. */
export async function drainPendingBlobDeletes(
  env: LawhEnv,
  tenantId: string,
): Promise<{ deleted: string[]; failed: string[] }> {
  if (!ID.test(tenantId)) return { deleted: [], failed: [] };
  const bucket = new ScopedBucket(env.BLOBS, tenantId);
  const deleted: string[] = [];
  const failed: string[] = [];
  const attempted = new Set<string>();
  const BATCH_LIMIT = 100;
  const MAX_BATCHES = 10;

  let cursor: { attempts: number; r2Key: string } | null = null;
  try {
    for (let round = 0; round < MAX_BATCHES; round += 1) {
      const res = await tenantCall(env, tenantId, {
        op: "pending_blob_deletes",
        limit: BATCH_LIMIT,
        ...(cursor === null ? {} : { afterAttempts: cursor.attempts, afterKey: cursor.r2Key }),
      });
      if (!res.ok) break;
      const data = (await res.json()) as { keys?: unknown; items?: unknown };
      const items: { key: string; attempts: number }[] = Array.isArray(data.items)
        ? data.items.filter(
            (item): item is { key: string; attempts: number } =>
              typeof item === "object" &&
              item !== null &&
              typeof (item as Record<string, unknown>)["key"] === "string" &&
              typeof (item as Record<string, unknown>)["attempts"] === "number",
          )
        : Array.isArray(data.keys)
          ? data.keys
              .filter((k): k is string => typeof k === "string")
              .map((key) => ({ key, attempts: 0 }))
          : [];
      if (items.length === 0) break;
      const last = items[items.length - 1]!;
      cursor = { attempts: last.attempts, r2Key: last.key };

      const todo = items.map((item) => item.key).filter((k) => !attempted.has(k));
      if (todo.length === 0) {
        if (items.length < BATCH_LIMIT) break;
        continue;
      }
      for (const k of todo) attempted.add(k);

      const results = await Promise.allSettled(todo.map((key) => bucket.delete(key)));
      const succeeded: string[] = [];
      for (let i = 0; i < todo.length; i += 1) {
        const key = todo[i]!;
        if (results[i]?.status === "fulfilled") succeeded.push(key);
        else failed.push(key);
      }
      if (succeeded.length > 0) {
        const ack = await tenantCall(env, tenantId, { op: "ack_blob_deletes", keys: succeeded });
        deleted.push(...succeeded);
        if (!ack.ok) break;
      }
      if (items.length < BATCH_LIMIT) break;
    }
  } finally {
    for (let i = 0; i < failed.length; i += BATCH_LIMIT) {
      try {
        await tenantCall(env, tenantId, { op: "nack_blob_deletes", keys: failed.slice(i, i + BATCH_LIMIT) });
      } catch {
        // Best-effort retry rotation: never mask drain results.
        break;
      }
    }
  }
  return { deleted, failed };
}

/** The tenant-wide live object that carries change-feed hints (`seq` only, never content). */
export const FEED_PROJECT = "_feed";

interface Principal {
  readonly account: string;
  readonly tenantId: string;
  /** `seat`: Tamma Desktop (Seat JWT + DPoP); `bearer`: hosted session token; `cookie`: browser. */
  readonly via: "seat" | "bearer" | "cookie";
  readonly token: string;
}

type AuthResult = Principal | { readonly error: "UNAUTHENTICATED" | "NOT_FOUND" };

async function seatLogin(env: LawhEnv, tenantId: string, account: string, jti: string, now: number, provision: boolean): Promise<Response> {
  return tenantCall(env, tenantId, { op: "seat_login", account, jti, jtiExpiresAt: now + 2 * DPOP_WINDOW_MS, provision });
}

/**
 * Data-rights requests (export, erasure, and `/api/me?provision=0` that Desktop asks before
 * them) never provision a workspace or join a member: an unknown or erased workspace answers
 * 404 and no row is written.
 */
function provisions(request: Request, url: URL): boolean {
  if (url.pathname === "/api/me") return url.searchParams.get("provision") !== "0";
  const t = TENANT_API.exec(url.pathname);
  if (t && (t[2] === "export" || t[2] === "account")) return false;
  if (request.method === "DELETE" && /^\/api\/t\/[a-z0-9_-]{1,64}$/.test(url.pathname)) return false;
  return true;
}

/** Resolves the caller: a Seat JWT (+ DPoP) first, then a hosted session bearer, then the cookie. */
async function authenticate(request: Request, env: LawhEnv, url: URL, options: AppOptions): Promise<AuthResult> {
  const token = bearer(request);
  if (token && looksLikeJwt(token)) {
    const keys = await seatKeys(env.TAMMA_SEAT_KEYS_URL, options.now, options.fetchKeys ?? defaultFetch);
    const id = await verifySeat(
      { method: request.method, path: url.pathname, bearer: token, dpop: request.headers.get("dpop"), deviceKey: request.headers.get("x-tamma-device-key") },
      keys,
      options.now,
    );
    if (!id) return { error: "UNAUTHENTICATED" };
    const r = await seatLogin(env, id.tenantId, id.account, id.jti, options.now, provisions(request, url));
    if (r.status === 401) return { error: "UNAUTHENTICATED" };
    if (!r.ok) return { error: "NOT_FOUND" };
    return { account: id.account, tenantId: id.tenantId, via: "seat", token };
  }
  const query = url.searchParams.get("session");
  const raw = token ?? query;
  if (raw) {
    const s = await verifySession(env.LAWH_SEED_HEX, raw, options.now);
    return s ? { account: s.account, tenantId: s.tenantId, via: "bearer", token: raw } : { error: "UNAUTHENTICATED" };
  }
  const cookie = readCookie(request, SESSION_COOKIE);
  const s = await verifySession(env.LAWH_SEED_HEX, cookie, options.now);
  return s && cookie ? { account: s.account, tenantId: s.tenantId, via: "cookie", token: cookie } : { error: "UNAUTHENTICATED" };
}

const defaultFetch: FetchLike = (u, init) => fetch(u, init);

/** Constant-time comparison of a submitted CSRF token with the expected one. */
function csrfMatches(given: string | null, expected: string): boolean {
  if (given === null) return false;
  const a = utf8(given);
  const b = utf8(expected);
  return a.byteLength === b.byteLength && ctEqual(a, b);
}

/** Writes from Tamma Desktop are sender-constrained (DPoP); a browser write needs the exact app origin. */
function writeAllowed(request: Request, p: Principal, appOrigin: string): boolean {
  if (!isWrite(request.method)) return true;
  if (p.via === "seat") {
    const origin = request.headers.get("origin");
    return origin === null || origin === appOrigin;
  }
  return humanWriteAllowed(request, appOrigin);
}

async function feedHint(env: LawhEnv, tenantId: string, seq: unknown): Promise<void> {
  if (typeof seq !== "number") return;
  try {
    await liveCall(env, tenantId, FEED_PROJECT, "/hint", { method: "POST", body: JSON.stringify({ seq }), headers: { "content-type": "application/json" } });
  } catch {
    // Best-effort push: Desktop's cursor sync never depends on the hint arriving.
  }
}

async function signedContentUrl(env: LawhEnv, tenantId: string, p: { pageId: string; projectId: string; version: number; grantGeneration: number; keyEpoch: number }, now: number) {
  const signed = await signVersionUrl(
    await contentKey(env.LAWH_SEED_HEX, tenantId, p.keyEpoch),
    { tenantId, projectId: p.projectId, pageId: p.pageId, version: p.version },
    { now, ttlMs: MAX_TTL_MS, keyEpoch: p.keyEpoch, audience: env.CONTENT_AUDIENCE, grantGeneration: p.grantGeneration },
  );
  return { url: `${env.CONTENT_ORIGIN}/s/${signed.token}${signed.path}`, expiresAt: signed.expiresAt };
}

function sha256Hex(text: string): Promise<string> {
  return crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)).then((d) => Array.from(new Uint8Array(d), (b) => b.toString(16).padStart(2, "0")).join(""));
}

const HANDOFF_CODE = /^([a-z0-9_-]{1,64})\.([A-Za-z0-9_-]{43})$/;
const WEB_PAGE = /^\/t\/([a-z0-9_-]{1,64})\/p\/([a-z0-9_-]{1,64})\/pages\/([a-z0-9_-]{1,64})(?:\/(answer|comment))?$/;
const WEB_INBOX = /^\/t\/([a-z0-9_-]{1,64})(?:\/inbox)?\/?$/;
const TENANT_API = /^\/api\/t\/([a-z0-9_-]{1,64})\/(events|handoff|live|export|account)$/;
/** Raw bytes inlined into one export; files past it are listed with `contentOmitted: true`. */
export const EXPORT_MAX_FILE_BYTES = 96 * 1024 * 1024;

/** A same-origin page or inbox path inside the tenant (never another origin, scheme or tenant,
 * and never a form-action path such as `/answer` or `/comment`). */
export function safeNext(tenantId: string, next: unknown): string | null {
  if (typeof next !== "string" || next.length > 512) return null;
  if (next === `/t/${tenantId}/inbox`) return next;
  const m = WEB_PAGE.exec(next);
  return m && m[1] === tenantId && m[4] === undefined ? next : null;
}

function redirect(location: string, extra: Record<string, string> = {}): Response {
  return new Response(null, { status: 303, headers: { location, "cache-control": "no-store", "referrer-policy": "no-referrer", ...extra } });
}

async function handleWeb(request: Request, env: LawhEnv, url: URL, options: AppOptions): Promise<Response> {
  const path = url.pathname;
  const html = (body: string, status = 200, extra: Record<string, string> = {}) => htmlResponse(body, env.CONTENT_ORIGIN, status, extra);
  if (path === CSS_PATH) {
    return new Response(CSS, { headers: { "content-type": "text/css; charset=utf-8", "cache-control": "public, max-age=300", "x-content-type-options": "nosniff" } });
  }
  if (path === "/auth/handoff") {
    if (request.method !== "GET") return fail("METHOD_NOT_ALLOWED");
    const code = url.searchParams.get("code") ?? "";
    const m = HANDOFF_CODE.exec(code);
    if (!m) return html(signInPage("That sign-in link is not valid. Open the page from Tamma Desktop again."), 401);
    const tenantId = m[1] ?? "";
    const r = await tenantCall(env, tenantId, { op: "handoff_redeem", codeHash: await sha256Hex(code) });
    if (!r.ok) return html(signInPage("That sign-in link expired or was already used. Open the page from Tamma Desktop again."), 401);
    const out = (await r.json()) as { account: string; next: string };
    const token = await issueSession(env.LAWH_SEED_HEX, { account: out.account, tenantId, expiresAt: options.now + WEB_SESSION_TTL_MS });
    return redirect(safeNext(tenantId, out.next) ?? `/t/${tenantId}/inbox`, { "set-cookie": sessionCookie(token, WEB_SESSION_TTL_MS) });
  }
  if (path === "/auth/sign-out") {
    if (request.method !== "POST") return fail("METHOD_NOT_ALLOWED");
    if (!humanWriteAllowed(request, env.APP_ORIGIN)) return fail("FORBIDDEN_ORIGIN");
    return redirect("/", { "set-cookie": clearSessionCookie() });
  }

  const cookie = readCookie(request, SESSION_COOKIE);
  const session = await verifySession(env.LAWH_SEED_HEX, cookie, options.now);
  if (path === "/" || path === "") {
    return session ? redirect(`/t/${session.tenantId}/inbox`) : html(signInPage());
  }
  const page = WEB_PAGE.exec(path);
  const inbox = page ? null : WEB_INBOX.exec(path);
  if (!page && !inbox) return html(signInPage("Page not found."), 404);
  const tenantId = (page ?? inbox)?.[1] ?? "";
  if (!session || !cookie) return html(signInPage(), 401);
  // A session never crosses tenants: answer exactly like an unknown page.
  if (session.tenantId !== tenantId) return html(signInPage("Page not found."), 404);
  const account = session.account;

  if (inbox) {
    if (request.method !== "GET") return fail("METHOD_NOT_ALLOWED");
    const r = await tenantCall(env, tenantId, { op: "inbox", account });
    if (!r.ok) return html(signInPage("Page not found."), 404);
    const data = (await r.json()) as { pages: InboxPage[] };
    return html(inboxPage(tenantId, data.pages));
  }

  const [, , project = "", pageSlug = "", action] = page ?? [];
  const base = pageHref(tenantId, project, pageSlug);
  if (action) {
    if (request.method !== "POST") return fail("METHOD_NOT_ALLOWED");
    if (!humanWriteAllowed(request, env.APP_ORIGIN)) return fail("FORBIDDEN_ORIGIN");
    const form = await readForm(request, 16_384);
    if (!form || !csrfMatches(form.get("csrf"), await csrfToken(cookie))) return fail("FORBIDDEN_ORIGIN");
    const outcome = (r: Response, ok: string) => (r.ok ? ok : r.status === 409 ? "conflict" : r.status === 422 ? "secret" : "invalid");
    if (action === "answer") {
      const expectedSeq = Number(form.get("expectedSeq"));
      const notes = (form.get("notes") ?? "").trim();
      const r = await tenantCall(env, tenantId, {
        op: "answer", account, project, page: pageSlug, surface: "web",
        decisionId: form.get("decisionId"), optionId: form.get("optionId"),
        expectedSeq: Number.isSafeInteger(expectedSeq) ? expectedSeq : -1,
        ...(notes ? { notes } : {}),
      });
      if (r.ok) await feedHint(env, tenantId, ((await r.json()) as { seq?: unknown }).seq);
      return redirect(`${base}?m=${outcome(r, "answered")}`);
    }
    const body = (form.get("body") ?? "").trim();
    const r = await tenantCall(env, tenantId, { op: "comment", account, project, page: pageSlug, body });
    if (r.ok) await feedHint(env, tenantId, ((await r.json()) as { seq?: unknown }).seq);
    return redirect(`${base}?m=${outcome(r, "commented")}`);
  }
  if (request.method !== "GET") return fail("METHOD_NOT_ALLOWED");
  const r = await tenantCall(env, tenantId, { op: "web_page", account, project, page: pageSlug });
  if (!r.ok) return html(signInPage("Page not found."), 404);
  const view = (await r.json()) as { pageId: string; projectId: string; version: number; grantGeneration: number; keyEpoch: number; role: string; decisions: WebDecision[]; comments: WebComment[] };
  if (!Number.isSafeInteger(view.grantGeneration) || !Number.isSafeInteger(view.keyEpoch)) return html(signInPage("Page not found."), 404);
  const signed = await signedContentUrl(env, tenantId, view, options.now);
  const notice = noticeText(url.searchParams.get("m"));
  return html(
    pageView({
      tenant: tenantId, project, page: pageSlug, version: view.version, account, role: view.role,
      contentUrl: signed.url, csrf: await csrfToken(cookie), decisions: view.decisions, comments: view.comments,
      ...(notice ? { notice } : {}),
    }),
  );
}


interface ExportFile { path: string; r2Key?: string; mime: string; size: number; sha256: string; contentBase64?: string; contentOmitted?: boolean }

function base64(bytes: Uint8Array): string {
  let bin = "";
  for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(bin);
}

/** The tenant export with every file's bytes inlined (up to `EXPORT_MAX_FILE_BYTES`); blob keys never leave. */
async function exportWorkspace(env: LawhEnv, tenantId: string, account: string): Promise<Response> {
  const r = await tenantCall(env, tenantId, { op: "export", account });
  if (!r.ok) return fail("NOT_FOUND");
  const data = (await r.json()) as { pages: { versions: { files: ExportFile[] }[] }[] } & Record<string, unknown>;
  const bucket = new ScopedBucket(env.BLOBS, tenantId);
  let budget = EXPORT_MAX_FILE_BYTES;
  for (const page of data.pages) {
    for (const version of page.versions) {
      for (const f of version.files) {
        const key = f.r2Key;
        delete f.r2Key;
        if (key === undefined || f.size > budget) {
          f.contentOmitted = true;
          continue;
        }
        const object = await bucket.get(key).catch(() => null);
        if (!object) {
          f.contentOmitted = true;
          continue;
        }
        const bytes = new Uint8Array(await object.arrayBuffer());
        budget -= bytes.byteLength;
        f.contentBase64 = base64(bytes);
      }
    }
  }
  return new Response(JSON.stringify(data), {
    status: 200,
    headers: {
      "content-type": "application/json; charset=utf-8",
      "content-disposition": `attachment; filename="lawh-export-${tenantId}.json"`,
      "cache-control": "no-store",
      "x-content-type-options": "nosniff",
      "referrer-policy": "no-referrer",
    },
  });
}

/** Closes every live socket of an erased workspace or account (grant generation fence). */
async function fenceAll(env: LawhEnv, tenantId: string, out: { grantGeneration?: unknown; projectIds?: unknown }): Promise<void> {
  const ids = Array.isArray(out.projectIds) ? out.projectIds.filter((x): x is string => typeof x === "string") : [];
  for (const pid of [...ids, FEED_PROJECT]) {
    try {
      await liveCall(env, tenantId, pid, "/fence", { method: "POST", body: JSON.stringify({ grantGeneration: out.grantGeneration }), headers: { "content-type": "application/json" } });
    } catch {
      // The tenant already refuses every read; a socket that missed the fence finds nothing.
    }
  }
}

/** Runs an erasure op and fences the live sockets it affected. */
async function erasure(env: LawhEnv, tenantId: string, body: Record<string, unknown>): Promise<Response> {
  const r = await tenantCall(env, tenantId, body);
  if (!r.ok) return r;
  const out = (await r.json()) as Record<string, unknown>;
  await fenceAll(env, tenantId, out);
  return json({ erased: true, counts: out["counts"] ?? {}, blobsDeleted: out["blobsDeleted"] ?? 0, blobsPending: out["blobsPending"] ?? 0 });
}

/** Account-erasure hook (Tamma account deletion): `{tenantId}` erases the workspace,
 * `{tenantId, account}` the person's data in it. Off (404) unless LAWH_ERASURE_TOKEN is set. */
async function internalErase(request: Request, env: LawhEnv): Promise<Response> {
  const expected = env.LAWH_ERASURE_TOKEN ?? "";
  const given = bearer(request) ?? "";
  if (expected.length < 32 || !csrfMatches(given, expected)) return fail("NOT_FOUND");
  if (request.method !== "POST") return fail("METHOD_NOT_ALLOWED");
  const body = await readJson(request, 2048);
  const tenantId = body?.["tenantId"];
  const account = body?.["account"];
  if (typeof tenantId !== "string" || !ID.test(tenantId)) return fail("BAD_REQUEST");
  if (account !== undefined && (typeof account !== "string" || !/^[a-z0-9_.-]{1,64}$/.test(account))) return fail("BAD_REQUEST");
  return erasure(env, tenantId, account === undefined ? { op: "erase_system" } : { op: "erase_account_system", target: account });
}

export async function handleApp(request: Request, env: LawhEnv, options: AppOptions): Promise<Response> {
  const url = new URL(request.url);
  // HTTPS only: a deployment configured with a plain-http origin serves nothing; and pages must
  // never share the app's origin (the content worker refuses the same misconfiguration).
  if (url.origin !== env.APP_ORIGIN || url.protocol !== "https:" || env.CONTENT_ORIGIN === env.APP_ORIGIN) return fail("NOT_FOUND");
  if (url.pathname === "/healthz") return json({ ok: true });
  if (url.pathname === "/internal/erase") return internalErase(request, env);
  if (!url.pathname.startsWith("/api/")) return handleWeb(request, env, url, options);

  const isSeat = (bearer(request) ?? "").split(".").length === 3;
  if (isWrite(request.method) && !isSeat && !humanWriteAllowed(request, env.APP_ORIGIN)) return fail("FORBIDDEN_ORIGIN");

  if (url.pathname === "/api/me") {
    if (request.method !== "GET") return fail("METHOD_NOT_ALLOWED");
    const p = await authenticate(request, env, url, options);
    if ("error" in p) return fail(p.error);
    const r = await tenantCall(env, p.tenantId, { op: "inbox", account: p.account });
    if (!r.ok) return fail("NOT_FOUND");
    const data = (await r.json()) as { role: string };
    return json({ tenantId: p.tenantId, account: p.account, role: data.role, appOrigin: env.APP_ORIGIN, contentOrigin: env.CONTENT_ORIGIN });
  }

  const tenantRoute = TENANT_API.exec(url.pathname);
  const m = tenantRoute ? null : ROUTE.exec(url.pathname);
  if (!tenantRoute && !m) return fail("NOT_FOUND");
  const auth = await authenticate(request, env, url, options);
  if ("error" in auth) return fail(auth.error === "NOT_FOUND" ? "NOT_FOUND" : "UNAUTHENTICATED");
  if (!writeAllowed(request, auth, env.APP_ORIGIN)) return fail("FORBIDDEN_ORIGIN");
  const account = auth.account;

  if (tenantRoute) {
    const [, tenantId = "", what] = tenantRoute;
    if (auth.tenantId !== tenantId) return fail("NOT_FOUND");
    if (what === "events") {
      if (request.method !== "GET") return fail("METHOD_NOT_ALLOWED");
      const after = Number(url.searchParams.get("after") ?? "0");
      const limit = Number(url.searchParams.get("limit") ?? "100");
      return tenantCall(env, tenantId, { op: "events", account, after, limit });
    }
    if (what === "export") {
      if (request.method !== "GET") return fail("METHOD_NOT_ALLOWED");
      return exportWorkspace(env, tenantId, account);
    }
    if (what === "account") {
      if (request.method !== "DELETE") return fail("METHOD_NOT_ALLOWED");
      return erasure(env, tenantId, { op: "erase_account", account });
    }
    if (what === "handoff") {
      if (request.method !== "POST" || auth.via !== "seat") return fail("METHOD_NOT_ALLOWED");
      const body = await readJson(request, 2048);
      const next = safeNext(tenantId, body?.["next"]) ?? `/t/${tenantId}/inbox`;
      const code = `${tenantId}.${b64url(crypto.getRandomValues(new Uint8Array(32)))}`;
      const r = await tenantCall(env, tenantId, { op: "handoff_create", account, codeHash: await sha256Hex(code), next });
      if (!r.ok) return r;
      const out = (await r.json()) as { expiresAt: number };
      return json({ url: `${env.APP_ORIGIN}/auth/handoff?code=${code}`, expiresAt: out.expiresAt });
    }
    // Tenant-wide live feed: content-free `{type: "hint", seq}` pushes for Desktop sync.
    if (request.method !== "GET" || (request.headers.get("upgrade") ?? "").toLowerCase() !== "websocket") return fail("BAD_REQUEST");
    const r = await tenantCall(env, tenantId, { op: "feed_access", account });
    if (!r.ok) return fail("NOT_FOUND");
    const access = (await r.json()) as { grantGeneration: number };
    return liveCall(env, tenantId, FEED_PROJECT, "/connect", {
      method: "GET",
      headers: { upgrade: "websocket", [INTERNAL.subject]: account, [INTERNAL.generation]: String(access.grantGeneration) },
    });
  }

  const [, tenantId = "", project, live, page, action, members] = m ?? [];
  // A session never crosses tenants: answer exactly like an unknown tenant.
  if (auth.tenantId !== tenantId) return fail("NOT_FOUND");

  if (members && !project) {
    if (request.method !== "POST") return fail("METHOD_NOT_ALLOWED");
    const body = await readJson(request, 4096);
    if (!body) return fail("BAD_REQUEST");
    const r = await tenantCall(env, tenantId, { op: "member_set", account, target: body["account"], role: body["role"] ?? null });
    if (!r.ok) return r;
    const out = (await r.json()) as { grantGeneration: number; projectIds: string[] };
    for (const pid of [...out.projectIds, FEED_PROJECT]) {
      await liveCall(env, tenantId, pid, "/fence", { method: "POST", body: JSON.stringify({ grantGeneration: out.grantGeneration }), headers: { "content-type": "application/json" } });
    }
    return json({ grantGeneration: out.grantGeneration });
  }
  if (!project && !members) {
    if (request.method !== "DELETE") return fail("NOT_FOUND");
    return erasure(env, tenantId, { op: "erase", account });
  }
  if (!project) return fail("NOT_FOUND");

  if (live) {
    if (request.method !== "GET" || (request.headers.get("upgrade") ?? "").toLowerCase() !== "websocket") return fail("BAD_REQUEST");
    const r = await tenantCall(env, tenantId, { op: "live_access", account, project });
    if (!r.ok) return fail("NOT_FOUND");
    const access = (await r.json()) as { projectId: string; grantGeneration: number };
    return liveCall(env, tenantId, access.projectId, "/connect", {
      method: "GET",
      headers: { upgrade: "websocket", [INTERNAL.subject]: account, [INTERNAL.generation]: String(access.grantGeneration) },
    });
  }
  if (!page) return fail("NOT_FOUND");

  // Every page action is a POST (reads are the bare page path).
  if (action !== undefined && request.method !== "POST") return fail("METHOD_NOT_ALLOWED");
  switch (action) {
    case undefined: {
      if (request.method !== "GET") return fail("METHOD_NOT_ALLOWED");
      return tenantCall(env, tenantId, { op: "page", account, project, page });
    }
    case "versions": {
      const body = await readJson(request, MAX_PUBLISH_BODY);
      if (!body || !Array.isArray(body["files"])) return fail("BAD_REQUEST");
      // Decision wording is scanned before anything is staged (the tenant checks again).
      const wordingSecret = secretReason(...decisionTexts(Array.isArray(body["decisions"]) ? (body["decisions"] as unknown[]) : []));
      if (wordingSecret) return fail("UNPROCESSABLE", { reason: wordingSecret });
      const incoming: IncomingFile[] = [];
      for (const f of body["files"] as unknown[]) {
        const rec = (f ?? {}) as Record<string, unknown>;
        const bytes = typeof rec["contentBase64"] === "string" ? decodeBase64(rec["contentBase64"]) : typeof rec["content"] === "string" ? new TextEncoder().encode(rec["content"]) : null;
        if (typeof rec["path"] !== "string" || !bytes) return fail("BAD_REQUEST");
        incoming.push({ path: rec["path"], bytes });
      }
      const checked = await checkManifest(incoming);
      if (!checked.ok) return fail(checked.code, { reason: checked.reason });
      const idem = typeof body["idempotencyKey"] === "string" ? body["idempotencyKey"] : undefined;
      // Binds an idempotency key to exactly these bytes and decisions (a reused key with other content is a 409).
      const requestDigest = idem === undefined ? undefined : await sha256Hex(JSON.stringify([checked.files.map((f) => [f.path, f.sha256]), body["decisions"] ?? []]));
      const idemFields = idem === undefined ? {} : { idempotencyKey: idem, requestDigest, project, page };
      const publishId = newId("pb", options.now);
      const staged = checked.files.map((f) => ({
        ...f,
        r2Key: blobKey(tenantId, f.sha256, ulid(options.now)),
      }));
      const plannedKeys = staged.map((f) => f.r2Key);
      // Authorize and durably pre-register staged keys before touching R2 so an outsider cannot
      // fill a tenant's bucket and aborted/failed uploads are never orphaned even if the DO drops.
      const probe = await tenantCall(env, tenantId, { op: "can_publish", account, publishId, stagedKeys: plannedKeys, ...idemFields });
      if (probe.status === 409) return probe;
      if (!probe.ok) return fail("NOT_FOUND");
      const probeBody = (await probe.json()) as { hasPendingBlobDeletes?: unknown; replay?: unknown };
      // The same publish already committed (a retry after a lost reply): nothing is uploaded again.
      if (probeBody.replay) return json(probeBody.replay);
      if (probeBody.hasPendingBlobDeletes === true) {
        try {
          await drainPendingBlobDeletes(env, tenantId);
        } catch {
          // Best-effort sweep: never fail a publish because an earlier cleanup retry failed.
        }
      }
      const bucket = new ScopedBucket(env.BLOBS, tenantId);
      const written: string[] = [];
      const files = [];
      try {
        for (const f of staged) {
          written.push(f.r2Key);
          await bucket.put(f.r2Key, f.bytes.slice().buffer);
          files.push({ path: f.path, r2Key: f.r2Key, mime: f.mime, size: f.bytes.byteLength, sha256: f.sha256 });
        }
      } catch (error) {
        // Staging failed before TenantDO.publish was called: fence publishId and clean up written blobs.
        const unwritten = plannedKeys.slice(written.length);
        await reconcileAbortedPublish(env, tenantId, publishId, written);
        await deleteUncommittedBlobs(env, tenantId, bucket, written, unwritten);
        throw error;
      }
      let r: Response;
      try {
        r = await tenantCall(env, tenantId, {
          op: "publish",
          publishId,
          account,
          project,
          page,
          files,
          decisions: body["decisions"] ?? [],
          expectedBaseVersion: body["expectedBaseVersion"],
          ...idemFields,
        });
      } catch (error) {
        // Ambiguous outcome: TenantDO may have rolled back, committed before the reply was lost,
        // or still be processing the request. Durably fence publishId before deleting anything.
        const uncommitted = await reconcileAbortedPublish(env, tenantId, publishId, written);
        await deleteUncommittedBlobs(env, tenantId, bucket, uncommitted);
        throw error;
      }
      if (!r.ok) {
        // 4xx responses are confirmed rejections (TenantDO already fenced publishId for manager+ errors);
        // 5xx responses may be ambiguous runtime/proxy errors and must fence before deleting.
        const uncommitted = r.status >= 500 ? await reconcileAbortedPublish(env, tenantId, publishId, written) : written;
        await deleteUncommittedBlobs(env, tenantId, bucket, uncommitted);
        return r;
      }
      const out = (await r.json()) as { pageId: string; projectId: string; version: number; seq?: number; replayed?: boolean };
      if (out.replayed) {
        // Lost the race to an identical retry: this attempt's staged blobs are not referenced.
        await deleteUncommittedBlobs(env, tenantId, bucket, written);
        return json(out);
      }
      await liveCall(env, tenantId, out.projectId, "/hint", { method: "POST", body: JSON.stringify({ seq: out.version }), headers: { "content-type": "application/json" } });
      await feedHint(env, tenantId, out.seq);
      return json(out);
    }
    case "answers": {
      const body = await readJson(request, 8192);
      if (!body) return fail("BAD_REQUEST");
      const r = await tenantCall(env, tenantId, {
        op: "answer", account, project, page,
        decisionId: body["decisionId"], decisionKey: body["decisionKey"], optionId: body["optionId"], expectedSeq: body["expectedSeq"],
        notes: body["notes"], idempotencyKey: body["idempotencyKey"],
      });
      if (!r.ok) return r;
      const out = (await r.json()) as { seq?: number; replayed?: boolean };
      if (!out.replayed) await feedHint(env, tenantId, out.seq);
      return json(out);
    }
    case "comments": {
      const body = await readJson(request, 16_384);
      if (!body) return fail("BAD_REQUEST");
      const r = await tenantCall(env, tenantId, { op: "comment", account, project, page, body: body["body"], sectionId: body["sectionId"], clientId: body["clientId"] });
      if (!r.ok) return r;
      const out = (await r.json()) as { seq?: number; replayed?: boolean };
      if (!out.replayed) await feedHint(env, tenantId, out.seq);
      return json(out);
    }
    case "content-url": {
      const r = await tenantCall(env, tenantId, { op: "page", account, project, page });
      if (!r.ok) return fail("NOT_FOUND");
      const p = (await r.json()) as { pageId: string; projectId: string; version: number; grantGeneration: number; keyEpoch: number };
      const signed = await signedContentUrl(env, tenantId, p, options.now);
      return json({
        ...signed,
        contentOrigin: env.CONTENT_ORIGIN,
        webUrl: `${env.APP_ORIGIN}${pageHref(tenantId, project ?? "", page)}`,
        version: p.version,
      });
    }
    default:
      return contentNotFound();
  }
}

const worker = {
  fetch(request: Request, env: LawhEnv): Promise<Response> {
    return handleApp(request, env, { now: Date.now() });
  },
};

export default worker;
