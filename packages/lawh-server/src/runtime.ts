/**
 * Structural views of the Cloudflare Workers / Durable Objects / R2 runtime (same approach
 * as `apps/relay`): production compiles against the real types (`typecheck/workers-compat.ts`
 * proves assignability) and tests run against hermetic fakes.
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
}

export interface DurableObjectStorageLike {
  readonly sql: SqlStorageLike;
  transactionSync<T>(closure: () => T): T;
  /** The scheduled alarm time (ms since epoch), or null. */
  getAlarm(): Promise<number | null>;
  setAlarm(scheduledTime: number): Promise<void>;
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
}

export interface DurableObjectIdLike {
  toString(): string;
}

export interface DurableObjectStubLike {
  fetch(request: Request): Promise<Response>;
}

/** Cloudflare data-location jurisdiction. Hosted Lawh only ever uses `"eu"`. */
export type JurisdictionLike = "eu";

export interface DurableObjectNamespaceLike {
  idFromName(name: string): DurableObjectIdLike;
  get(id: DurableObjectIdLike): DurableObjectStubLike;
  /** The same namespace restricted to one jurisdiction (objects created and stored only there). */
  jurisdiction(jurisdiction: JurisdictionLike): DurableObjectNamespaceLike;
}

/** Every Durable Object of hosted Lawh lives and stores its data in the EU. */
export const DATA_JURISDICTION: JurisdictionLike = "eu";

/** The stub for `name` in the EU jurisdiction (the only way the Workers address an object). */
export function euStub(namespace: DurableObjectNamespaceLike, name: string): DurableObjectStubLike {
  const eu = namespace.jurisdiction(DATA_JURISDICTION);
  return eu.get(eu.idFromName(name));
}

export interface R2ObjectBodyLike {
  arrayBuffer(): Promise<ArrayBuffer>;
}

export interface R2BucketLike {
  get(key: string): Promise<R2ObjectBodyLike | null>;
  put(key: string, value: ArrayBuffer): Promise<unknown>;
  delete(keys: string): Promise<void>;
  list(options: { prefix: string; cursor?: string; limit?: number }): Promise<{ objects: { key: string }[]; truncated: boolean; cursor?: string }>;
}

/** Bindings, vars and secrets shared by the app and content Workers. */
export interface LawhEnv {
  readonly TENANT_DO: DurableObjectNamespaceLike;
  readonly LIVE_DO: DurableObjectNamespaceLike;
  readonly BLOBS: R2BucketLike;
  /** Exact app origin, e.g. `https://app.lawh.example`. */
  readonly APP_ORIGIN: string;
  /** Exact content origin (a different host), e.g. `https://content.lawh.example`. */
  readonly CONTENT_ORIGIN: string;
  readonly CONTENT_AUDIENCE: string;
  /** Secret (`wrangler secret put LAWH_SEED_HEX`): 32-byte deployment seed, hex. Never committed. */
  readonly LAWH_SEED_HEX: string;
  /**
   * Tamma account seat keys (tamma-desktop-web `/.well-known/tamma-seat-keys.json`, https).
   * Unset: Tamma Desktop sign-in is off (fails closed with 401).
   */
  readonly TAMMA_SEAT_KEYS_URL?: string;
  /**
   * Secret (`wrangler secret put LAWH_ERASURE_TOKEN`) for the account-erasure hook
   * (`POST /internal/erase`). Unset: the hook is off (404).
   */
  readonly LAWH_ERASURE_TOKEN?: string;
}

export const WS_OPEN = 1;
