/**
 * Minimal structural views of the Cloudflare Workers / Durable Objects runtime.
 *
 * The relay is written against these instead of the ambient
 * `@cloudflare/workers-types` globals so the same source compiles for the
 * Workers runtime *and* runs under the hermetic Node test runtime
 * (`test/harness/`). `typecheck/workers-compat.ts` proves the real Cloudflare
 * types are assignable to these interfaces, so the fakes cannot drift from
 * production shapes without breaking `pnpm typecheck`.
 */

export type SqlValue = ArrayBuffer | string | number | null;
export type SqlRow = Record<string, SqlValue>;

export interface SqlCursorLike<T extends SqlRow> {
  toArray(): T[];
  one(): T;
  readonly rowsWritten: number;
}

export interface SqlStorageLike {
  exec<T extends SqlRow>(query: string, ...bindings: unknown[]): SqlCursorLike<T>;
  readonly databaseSize: number;
}

export interface DurableObjectStorageLike {
  readonly sql: SqlStorageLike;
  transactionSync<T>(closure: () => T): T;
  getAlarm(): Promise<number | null>;
  setAlarm(scheduledTime: number): Promise<void>;
  deleteAlarm(): Promise<void>;
}

export interface WebSocketLike {
  send(message: string | ArrayBuffer | ArrayBufferView): void;
  close(code?: number, reason?: string): void;
  serializeAttachment(attachment: unknown): void;
  deserializeAttachment(): unknown;
  readonly readyState: number;
}

export interface DurableObjectStateLike {
  readonly storage: DurableObjectStorageLike;
  acceptWebSocket(ws: WebSocketLike, tags?: string[]): void;
  getWebSockets(tag?: string): WebSocketLike[];
  setWebSocketAutoResponse(pair?: unknown): void;
}

export interface DurableObjectIdLike {
  toString(): string;
}

export interface DurableObjectStubLike {
  fetch(request: Request): Promise<Response>;
}

export interface DurableObjectNamespaceLike {
  idFromName(name: string): DurableObjectIdLike;
  get(id: DurableObjectIdLike): DurableObjectStubLike;
}

/** Bindings and vars from `wrangler.toml`. */
export interface RelayEnv {
  readonly HOST_RELAY: DurableObjectNamespaceLike;
  /** Optional push gateway that turns `{ wakeCode }` into an APNs/FCM wake. */
  readonly PUSH_GATEWAY_URL?: string;
  /** Secret (`wrangler secret put PUSH_GATEWAY_TOKEN`), never committed. */
  readonly PUSH_GATEWAY_TOKEN?: string;
  /** Public origin used for DPoP `htu` checks behind a proxy, e.g. https://relay.example.com */
  readonly RELAY_PUBLIC_ORIGIN?: string;
  /**
   * Optional Workers Rate Limiting binding: a cheap per-client gate applied
   * before DPoP verification and before any Durable Object is touched.
   */
  readonly INGRESS_RATE_LIMITER?: RateLimiterLike;
}

export interface RateLimiterLike {
  limit(options: { key: string }): Promise<{ success: boolean }>;
}

export const WS_OPEN = 1;
