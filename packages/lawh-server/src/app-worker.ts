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
import { ID, newId, ulid } from "./ids.js";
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
      const checked = await checkManifest(incoming);
      if (!checked.ok) return fail(checked.code, { reason: checked.reason });
      const publishId = newId("pb", options.now);
      const staged = checked.files.map((f) => ({
        ...f,
        r2Key: blobKey(tenantId, f.sha256, ulid(options.now)),
      }));
      const plannedKeys = staged.map((f) => f.r2Key);
      // Authorize and durably pre-register staged keys before touching R2 so an outsider cannot
      // fill a tenant's bucket and aborted/failed uploads are never orphaned even if the DO drops.
      const probe = await tenantCall(env, tenantId, { op: "can_publish", account, publishId, stagedKeys: plannedKeys });
      if (!probe.ok) return fail("NOT_FOUND");
      const probeBody = (await probe.json()) as { hasPendingBlobDeletes?: unknown };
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
