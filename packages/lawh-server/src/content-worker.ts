/**
 * Exact content-origin Worker. Serves nothing but signed version files:
 *
 *   GET /s/<token>/v/<tenant>/<project>/<page>/<version>/<file>
 *
 * The token is path-embedded so relative asset URLs inside the page inherit it. A request
 * is served only if the host is the exact content origin, fetch metadata says it is a frame
 * (HTML) or a subresource (assets), the tenant DO knows the exact (project, page, version,
 * file) in an active version, and the MAC verifies under the tenant's content key for the
 * current grant generation. Every failure is the same 404.
 */

import { contentHeaders, DESKTOP_FRAME_ANCESTORS, fetchDestAllowed, parseVersionPath, verifyVersionUrl } from "@tamma/lawh-viewer";

import { contentNotFound } from "./http.js";
import { contentKey } from "./keys.js";
import { R2PathError, ScopedBucket } from "./r2-paths.js";
import { euStub, type LawhEnv } from "./runtime.js";
import { INTERNAL_TENANT } from "./tenant-do.js";

const PREFIX = /^\/s\/(v1\.[0-9]{1,10}\.[0-9]{1,16}\.[0-9]{1,16}\.[0-9a-f]{64})(\/v\/.+)$/;

export interface ContentOptions {
  readonly now: number;
}

export async function handleContent(request: Request, env: LawhEnv, options: ContentOptions): Promise<Response> {
  const url = new URL(request.url);
  if (url.origin !== env.CONTENT_ORIGIN || env.CONTENT_ORIGIN === env.APP_ORIGIN || url.protocol !== "https:") return contentNotFound();
  if (request.method !== "GET" && request.method !== "HEAD") return contentNotFound();
  if (url.search !== "" || request.headers.has("authorization") || request.headers.has("cookie")) return contentNotFound();
  const m = PREFIX.exec(url.pathname);
  if (!m) return contentNotFound();
  const token = m[1] ?? "";
  const coords = parseVersionPath(decodeURIComponent(m[2] ?? ""));
  if (!coords) return contentNotFound();
  const isHtml = /\.html?$/i.test(coords.file);
  if (!fetchDestAllowed(request.headers.get("sec-fetch-dest"), isHtml)) return contentNotFound();

  const stub = euStub(env.TENANT_DO, coords.tenantId);
  const r = await stub.fetch(
    new Request("https://tenant.internal/op", {
      method: "POST",
      headers: { [INTERNAL_TENANT]: coords.tenantId, "content-type": "application/json" },
      body: JSON.stringify({ op: "content_access", projectId: coords.projectId, pageId: coords.pageId, version: coords.version, file: coords.file }),
    }),
  );
  if (!r.ok) return contentNotFound();
  const access = (await r.json()) as { r2Key: string; mime: string; grantGeneration: number; keyEpoch: number };
  const ok = await verifyVersionUrl(coords, token, {
    now: options.now,
    audience: env.CONTENT_AUDIENCE,
    grantGeneration: access.grantGeneration,
    keyFor: async (epoch) => (epoch === access.keyEpoch ? contentKey(env.LAWH_SEED_HEX, coords.tenantId, epoch) : null),
  });
  if (!ok) return contentNotFound();
  let object;
  try {
    object = await new ScopedBucket(env.BLOBS, coords.tenantId).get(access.r2Key);
  } catch (e) {
    if (e instanceof R2PathError) return contentNotFound();
    throw e;
  }
  if (!object) return contentNotFound();
  // Framed by the web app pages and by the Tamma Desktop Decisions tab (exact shell origins).
  const headers = contentHeaders({ frameAncestors: [env.APP_ORIGIN, ...DESKTOP_FRAME_ANCESTORS], mime: access.mime });
  return new Response(request.method === "HEAD" ? null : await object.arrayBuffer(), { status: 200, headers });
}

const worker = {
  fetch(request: Request, env: LawhEnv): Promise<Response> {
    return handleContent(request, env, { now: Date.now() });
  },
};

export default worker;
