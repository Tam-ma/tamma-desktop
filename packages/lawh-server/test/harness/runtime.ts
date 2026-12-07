/**
 * Hermetic Workers runtime for tests: `node:sqlite`-backed DO storage, an in-memory R2, a
 * namespace that keeps one instance per name (and can drop instances to simulate
 * hibernation, keeping only storage and accepted sockets) and fake sockets.
 */
import { DatabaseSync } from "node:sqlite";

import { LiveDO } from "../../src/live-do.js";
import type {
  DurableObjectIdLike,
  DurableObjectNamespaceLike,
  DurableObjectStateLike,
  DurableObjectStubLike,
  LawhEnv,
  R2BucketLike,
  SqlCursorLike,
  SqlRow,
  SqlStorageLike,
  SqlValue,
  WebSocketLike,
} from "../../src/runtime.js";
import { TenantDO } from "../../src/tenant-do.js";

function toBinding(v: unknown): string | number | null | Uint8Array {
  if (v === null || v === undefined) return null;
  if (typeof v === "string" || typeof v === "number") return v;
  if (v instanceof ArrayBuffer) return new Uint8Array(v.slice(0));
  throw new TypeError(`unsupported SQL binding type: ${typeof v}`);
}

function fromColumn(v: unknown): SqlValue {
  if (v === null || typeof v === "string" || typeof v === "number") return v;
  if (typeof v === "bigint") return Number(v);
  if (v instanceof Uint8Array) return v.buffer.slice(v.byteOffset, v.byteOffset + v.byteLength) as ArrayBuffer;
  throw new TypeError("unsupported SQL column type");
}

export class FakeSql implements SqlStorageLike {
  readonly db = new DatabaseSync(":memory:");

  exec<T extends SqlRow>(query: string, ...bindings: unknown[]): SqlCursorLike<T> {
    const stmt = this.db.prepare(query);
    const rows = (/^\s*(select|with)\b/i.test(query) ? stmt.all(...bindings.map(toBinding)) : (stmt.run(...bindings.map(toBinding)), [])) as Record<string, unknown>[];
    const mapped = rows.map((r) => {
      const out: SqlRow = {};
      for (const [k, v] of Object.entries(r)) out[k] = fromColumn(v);
      return out as T;
    });
    return {
      toArray: () => mapped,
      one: () => {
        if (mapped.length !== 1) throw new Error("expected exactly one row");
        return mapped[0] as T;
      },
      rowsWritten: 0,
    };
  }

  transactionSync<T>(closure: () => T): T {
    this.db.exec("SAVEPOINT tx");
    try {
      const out = closure();
      this.db.exec("RELEASE tx");
      return out;
    } catch (e) {
      this.db.exec("ROLLBACK TO tx");
      this.db.exec("RELEASE tx");
      throw e;
    }
  }
}

export class FakeSocket implements WebSocketLike {
  readyState = 1;
  readonly received: string[] = [];
  closed: { code: number; reason: string } | null = null;
  private attachment: unknown = null;

  send(message: string | ArrayBuffer | ArrayBufferView): void {
    if (this.readyState !== 1) throw new Error("socket closed");
    this.received.push(typeof message === "string" ? message : "<binary>");
  }

  close(code?: number, reason?: string): void {
    if (this.readyState === 3) return;
    this.readyState = 3;
    this.closed = { code: code ?? 1005, reason: reason ?? "" };
  }

  serializeAttachment(a: unknown): void {
    if (JSON.stringify(a).length > 2048) throw new Error("attachment exceeds 2 KiB");
    this.attachment = structuredClone(a);
  }

  deserializeAttachment(): unknown {
    return structuredClone(this.attachment);
  }
}

export class FakeState implements DurableObjectStateLike {
  readonly sql = new FakeSql();
  readonly sockets: { ws: FakeSocket; tags: string[] }[] = [];
  /** The scheduled alarm (tests fire it by calling the object's `alarm()`). */
  alarm: number | null = null;
  readonly storage = {
    sql: this.sql,
    transactionSync: <T>(c: () => T) => this.sql.transactionSync(c),
    getAlarm: async () => this.alarm,
    setAlarm: async (t: number) => {
      this.alarm = t;
    },
  };

  acceptWebSocket(ws: WebSocketLike, tags: string[] = []): void {
    this.sockets.push({ ws: ws as FakeSocket, tags });
  }

  getWebSockets(tag?: string): WebSocketLike[] {
    return this.sockets.filter((s) => s.ws.readyState !== 3 && (tag === undefined || s.tags.includes(tag))).map((s) => s.ws);
  }
}

type Instance = { fetch(r: Request): Promise<Response> };

/**
 * A namespace whose objects are reachable only through `jurisdiction("eu")`: a plain `get` on
 * the root namespace throws, so every Worker path is proven to address the EU jurisdiction.
 */
export class FakeNamespace<T extends Instance> implements DurableObjectNamespaceLike {
  readonly states = new Map<string, FakeState>();
  private readonly instances = new Map<string, T>();
  /** Jurisdictions requested by the Workers, in order. */
  readonly jurisdictions: string[] = [];

  constructor(
    private readonly make: (state: FakeState) => T,
    private readonly scope: string | null = null,
    private readonly root: FakeNamespace<T> | null = null,
  ) {}

  /** Depth of `get` calls made through an EU view (tests may wrap the root `get`). */
  private euDepth = 0;

  jurisdiction(j: "eu"): DurableObjectNamespaceLike {
    const root = this.root ?? this;
    root.jurisdictions.push(j);
    const view = new FakeNamespace<T>(this.make, j, root);
    view.get = (id) => {
      root.euDepth += 1;
      try {
        return root.get(id);
      } finally {
        root.euDepth -= 1;
      }
    };
    return view;
  }

  idFromName(name: string): DurableObjectIdLike {
    return { toString: () => name };
  }

  instance(name: string): T {
    if (this.root) return this.root.instance(name);
    let state = this.states.get(name);
    if (!state) {
      state = new FakeState();
      this.states.set(name, state);
    }
    let inst = this.instances.get(name);
    if (!inst) {
      inst = this.make(state);
      this.instances.set(name, inst);
    }
    return inst;
  }

  get(id: DurableObjectIdLike): DurableObjectStubLike {
    if (this.scope !== "eu" && this.euDepth === 0) throw new Error("Durable Object addressed outside the EU jurisdiction");
    const name = id.toString();
    return { fetch: (r: Request) => this.instance(name).fetch(r) };
  }

  /** Drops every in-memory instance (storage and accepted sockets survive). */
  hibernate(): void {
    (this.root ?? this).instances.clear();
  }
}

export class FakeR2 implements R2BucketLike {
  readonly objects = new Map<string, Uint8Array>();

  async get(key: string) {
    const v = this.objects.get(key);
    return v ? { arrayBuffer: async () => v.slice().buffer } : null;
  }

  async put(key: string, value: ArrayBuffer): Promise<unknown> {
    this.objects.set(key, new Uint8Array(value.slice(0)));
    return {};
  }

  async delete(key: string): Promise<void> {
    if (this.failDeletes.delete(key)) throw new Error("R2 delete failed");
    this.objects.delete(key);
  }

  /** Pages like R2 (default 1000 keys, `cursor` / `truncated`); `pageSize` forces small pages. */
  pageSize = 1000;
  /** Keys whose delete fails once (then succeeds), to exercise the retry queue. */
  readonly failDeletes = new Set<string>();

  async list(options: { prefix: string; cursor?: string; limit?: number }) {
    const all = [...this.objects.keys()].filter((k) => k.startsWith(options.prefix)).sort();
    const start = options.cursor ? Number(options.cursor) : 0;
    const size = Math.min(options.limit ?? this.pageSize, this.pageSize);
    const page = all.slice(start, start + size).map((key) => ({ key }));
    const next = start + size;
    return next < all.length ? { objects: page, truncated: true, cursor: String(next) } : { objects: page, truncated: false };
  }
}

export interface Harness {
  readonly env: LawhEnv;
  readonly tenants: FakeNamespace<TenantDO>;
  readonly lives: FakeNamespace<LiveDO>;
  readonly r2: FakeR2;
  /** Server sockets returned by live upgrades, in order. */
  readonly sockets: FakeSocket[];
}

export const APP = "https://app.lawh.example";
export const CONTENT = "https://content.lawh.example";
export const SEED = "4c".repeat(32);

export function harness(): Harness {
  const sockets: FakeSocket[] = [];
  const r2 = new FakeR2();
  const env = {} as { -readonly [K in keyof LawhEnv]: LawhEnv[K] };
  const tenants = new FakeNamespace((s) => new TenantDO(s, env));
  const lives = new FakeNamespace(
    (s) =>
      new LiveDO(s, env, {
        upgrade: () => {
          const server = new FakeSocket();
          sockets.push(server);
          // Node's Response refuses 101; the fake runtime signals the upgrade with 200.
          return { server, response: () => new Response(null, { status: 200, headers: { "x-test-upgraded": "1" } }) };
        },
      }),
  );
  Object.assign(env, { TENANT_DO: tenants, LIVE_DO: lives, BLOBS: r2, APP_ORIGIN: APP, CONTENT_ORIGIN: CONTENT, CONTENT_AUDIENCE: "lawh-content", LAWH_SEED_HEX: SEED });
  return { env, tenants, lives, r2, sockets };
}
