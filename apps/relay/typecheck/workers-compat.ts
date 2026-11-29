/**
 * Compile-time contract (run by `pnpm typecheck` via tsconfig.workers.json):
 * the real Cloudflare runtime types must be assignable to the structural
 * interfaces in `src/runtime.ts`, and the relay's exports must satisfy the
 * runtime's Worker / Durable Object handler shapes. If Cloudflare's API
 * shapes change, this file fails to compile instead of the fake test runtime
 * silently drifting from production.
 */

import type {
  DurableObjectNamespaceLike,
  DurableObjectStateLike,
  DurableObjectStorageLike,
  RateLimiterLike,
  RelayEnv,
  SqlStorageLike,
  WebSocketLike,
} from "@tamma/saqr-relay/runtime";
import { HostRelayDO } from "@tamma/saqr-relay/host-do";
import worker from "@tamma/saqr-relay/worker";

export function assertRuntimeCompat(
  state: DurableObjectState,
  storage: DurableObjectStorage,
  sql: SqlStorage,
  socket: WebSocket,
  namespace: DurableObjectNamespace,
  limiter: RateLimit,
): void {
  const stateLike: DurableObjectStateLike = state;
  const storageLike: DurableObjectStorageLike = storage;
  const sqlLike: SqlStorageLike = sql;
  const socketLike: WebSocketLike = socket;
  const namespaceLike: DurableObjectNamespaceLike = namespace;
  const limiterLike: RateLimiterLike = limiter;

  const env: RelayEnv = { HOST_RELAY: namespace, INGRESS_RATE_LIMITER: limiter };
  const instance: DurableObject = new HostRelayDO(state, env);
  const handler: ExportedHandler<RelayEnv> = worker;

  void [stateLike, storageLike, sqlLike, socketLike, namespaceLike, limiterLike, instance, handler];
}
