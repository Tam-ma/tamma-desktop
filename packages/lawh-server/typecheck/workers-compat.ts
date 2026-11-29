/**
 * Compile-time contract (run by `pnpm typecheck` via tsconfig.workers.json): the real
 * Cloudflare runtime types must be assignable to the structural interfaces in
 * `src/runtime.ts`, and the exports must satisfy the Worker / Durable Object handler shapes.
 */

import type { DurableObjectNamespaceLike, DurableObjectStateLike, DurableObjectStorageLike, LawhEnv, R2BucketLike, SqlStorageLike, WebSocketLike } from "../src/runtime.js";
import app, { LiveDO, TenantDO } from "../src/app-worker.js";
import content from "../src/content-worker.js";

export function assertRuntimeCompat(
  state: DurableObjectState,
  storage: DurableObjectStorage,
  sql: SqlStorage,
  socket: WebSocket,
  namespace: DurableObjectNamespace,
  bucket: R2Bucket,
): void {
  const stateLike: DurableObjectStateLike = state;
  const storageLike: DurableObjectStorageLike = storage;
  const sqlLike: SqlStorageLike = sql;
  const socketLike: WebSocketLike = socket;
  const namespaceLike: DurableObjectNamespaceLike = namespace;
  const bucketLike: R2BucketLike = bucket;
  const env: LawhEnv = {
    TENANT_DO: namespace,
    LIVE_DO: namespace,
    BLOBS: bucket,
    APP_ORIGIN: "https://app.example.invalid",
    CONTENT_ORIGIN: "https://content.example.invalid",
    CONTENT_AUDIENCE: "lawh-content",
    LAWH_SEED_HEX: "",
  };
  const tenant: DurableObject = new TenantDO(state, env);
  const live: DurableObject = new LiveDO(state, env);
  const appHandler: ExportedHandler<LawhEnv> = app;
  const contentHandler: ExportedHandler<LawhEnv> = content;
  void [stateLike, storageLike, sqlLike, socketLike, namespaceLike, bucketLike, tenant, live, appHandler, contentHandler];
}
