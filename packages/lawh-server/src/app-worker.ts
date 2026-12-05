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
 *
 * Unknown and unauthorized resources share one 404. Human writes need the exact app Origin
 * plus same-origin fetch metadata.
 */

import { MAX_TTL_MS, signVersionUrl } from "@tamma/lawh-viewer";

import { contentNotFound, fail, json, readJson } from "./http.js";
import { ID, ulid } from "./ids.js";
import { contentKey } from "./keys.js";
import { INTERNAL, LiveDO, liveObjectName } from "./live-do.js";
import { checkManifest, type IncomingFile } from "./manifest.js";
import { humanWriteAllowed, isWrite } from "./origin.js";
import { blobKey, ScopedBucket } from "./r2-paths.js";
import type { LawhEnv } from "./runtime.js";
import { bearer, verifySession } from "./session.js";
import { INTERNAL_TENANT, TenantDO } from "./tenant-do.js";

export { LiveDO, TenantDO };

const ROUTE = /^\/api\/t\/([a-z0-9_-]{1,64})(?:\/p\/([a-z0-9_-]{1,64})(?:\/(live)|\/pages\/([a-z0-9_-]{1,64})(?:\/(versions|answers|comments|content-url))?))?(?:\/(members))?$/;
const MAX_PUBLISH_BODY = 140 * 1024 * 1024;

export interface AppOptions {
  readonly now: number;
}

async function tenantCall(env: LawhEnv, tenantId: string, body: Record<string, unknown>): Promise<Response> {
  const stub = env.TENANT_DO.get(env.TENANT_DO.idFromName(tenantId));
  return stub.fetch(
    new Request("https://tenant.internal/op", {
      method: "POST",
      headers: { [INTERNAL_TENANT]: tenantId, "content-type": "application/json" },
      body: JSON.stringify(body),
    }),
  );
}

async function liveCall(env: LawhEnv, tenantId: string, projectId: string, path: string, init: RequestInit & { headers?: Record<string, string> }): Promise<Response> {
  const stub = env.LIVE_DO.get(env.LIVE_DO.idFromName(liveObjectName(tenantId, projectId)));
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

export async function handleApp(request: Request, env: LawhEnv, options: AppOptions): Promise<Response> {
  const url = new URL(request.url);
  if (url.origin !== env.APP_ORIGIN) return fail("NOT_FOUND");
  if (url.pathname === "/healthz") return json({ ok: true });
  const m = ROUTE.exec(url.pathname);
  if (!m) return fail("NOT_FOUND");
  const [, tenantId = "", project, live, page, action, members] = m;
  if (isWrite(request.method) && !humanWriteAllowed(request, env.APP_ORIGIN)) return fail("FORBIDDEN_ORIGIN");
  const session = await verifySession(env.LAWH_SEED_HEX, bearer(request) ?? url.searchParams.get("session"), options.now);
  if (!session) return fail("UNAUTHENTICATED");
  // A session never crosses tenants: answer exactly like an unknown tenant.
  if (session.tenantId !== tenantId) return fail("NOT_FOUND");
  const account = session.account;

  if (members && !project) {
    if (request.method !== "POST") return fail("METHOD_NOT_ALLOWED");
    const body = await readJson(request, 4096);
    if (!body) return fail("BAD_REQUEST");
    const r = await tenantCall(env, tenantId, { op: "member_set", account, target: body["account"], role: body["role"] ?? null });
    if (!r.ok) return r;
    const out = (await r.json()) as { grantGeneration: number; projectIds: string[] };
    for (const pid of out.projectIds) {
      await liveCall(env, tenantId, pid, "/fence", { method: "POST", body: JSON.stringify({ grantGeneration: out.grantGeneration }), headers: { "content-type": "application/json" } });
    }
    return json({ grantGeneration: out.grantGeneration });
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

  switch (action) {
    case undefined: {
      if (request.method !== "GET") return fail("METHOD_NOT_ALLOWED");
      return tenantCall(env, tenantId, { op: "page", account, project, page });
    }
    case "versions": {
      const body = await readJson(request, MAX_PUBLISH_BODY);
      if (!body || !Array.isArray(body["files"])) return fail("BAD_REQUEST");
      const incoming: IncomingFile[] = [];
      for (const f of body["files"] as unknown[]) {
        const rec = (f ?? {}) as Record<string, unknown>;
        const bytes = typeof rec["contentBase64"] === "string" ? decodeBase64(rec["contentBase64"]) : typeof rec["content"] === "string" ? new TextEncoder().encode(rec["content"]) : null;
        if (typeof rec["path"] !== "string" || !bytes) return fail("BAD_REQUEST");
        incoming.push({ path: rec["path"], bytes });
      }
      // Authorize before touching R2 so an outsider cannot fill a tenant's bucket.
      const probe = await tenantCall(env, tenantId, { op: "can_publish", account });
      if (!probe.ok) return fail("NOT_FOUND");
      const checked = await checkManifest(incoming);
      if (!checked.ok) return fail(checked.code, { reason: checked.reason });
      const bucket = new ScopedBucket(env.BLOBS, tenantId);
      const written: string[] = [];
      const files = [];
      let r: Response;
      try {
        for (const f of checked.files) {
          const key = blobKey(tenantId, f.sha256, ulid(options.now));
          written.push(key);
          await bucket.put(key, f.bytes.slice().buffer);
          files.push({ path: f.path, r2Key: key, mime: f.mime, size: f.bytes.byteLength, sha256: f.sha256 });
        }
        r = await tenantCall(env, tenantId, { op: "publish", account, project, page, files, decisions: body["decisions"] ?? [], expectedBaseVersion: body["expectedBaseVersion"] });
      } catch (error) {
        // Each key belongs to this upload, including a put or publish whose outcome is unknown.
        await Promise.allSettled(written.map((key) => bucket.delete(key)));
        throw error;
      }
      if (!r.ok) {
        // Compensate: a failed commit leaves no orphaned objects behind.
        await Promise.allSettled(written.map((key) => bucket.delete(key)));
        return r;
      }
      const out = (await r.json()) as { pageId: string; projectId: string; version: number };
      await liveCall(env, tenantId, out.projectId, "/hint", { method: "POST", body: JSON.stringify({ seq: out.version }), headers: { "content-type": "application/json" } });
      return json(out);
    }
    case "answers": {
      const body = await readJson(request, 8192);
      if (!body) return fail("BAD_REQUEST");
      return tenantCall(env, tenantId, { op: "answer", account, project, page, decisionId: body["decisionId"], optionId: body["optionId"], expectedSeq: body["expectedSeq"] });
    }
    case "comments": {
      const body = await readJson(request, 16_384);
      if (!body) return fail("BAD_REQUEST");
      return tenantCall(env, tenantId, { op: "comment", account, project, page, body: body["body"], sectionId: body["sectionId"] });
    }
    case "content-url": {
      const r = await tenantCall(env, tenantId, { op: "page", account, project, page });
      if (!r.ok) return fail("NOT_FOUND");
      const p = (await r.json()) as { pageId: string; projectId: string; version: number; grantGeneration: number; keyEpoch: number };
      const signed = await signVersionUrl(
        await contentKey(env.LAWH_SEED_HEX, tenantId, p.keyEpoch),
        { tenantId, projectId: p.projectId, pageId: p.pageId, version: p.version },
        { now: options.now, ttlMs: MAX_TTL_MS, keyEpoch: p.keyEpoch, audience: env.CONTENT_AUDIENCE, grantGeneration: p.grantGeneration },
      );
      return json({ url: `${env.CONTENT_ORIGIN}/s/${signed.token}${signed.path}`, expiresAt: signed.expiresAt });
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
