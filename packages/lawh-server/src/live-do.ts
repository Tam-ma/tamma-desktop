/**
 * Per-(tenantId, projectId) hibernating live Durable Object. The name is the unambiguous
 * `"<len>:<tenant>|<len>:<project>"` (identical to the Rust `live_object_name`). Sockets carry
 * only `{subject, grantGeneration}` in their attachment; hints are content-free sequence
 * numbers. A grant change raises the fence and closes every socket admitted under an older
 * generation; nothing in memory is required, so hibernation loses nothing.
 */

import { fail, json, readJson } from "./http.js";
import type { DurableObjectStateLike, LawhEnv, WebSocketLike } from "./runtime.js";

export const INTERNAL = {
  tenant: "x-lawh-internal-tenant",
  project: "x-lawh-internal-project",
  subject: "x-lawh-internal-subject",
  generation: "x-lawh-internal-generation",
} as const;

export const REVOKED_CLOSE = 4401;

export function liveObjectName(tenantId: string, projectId: string): string {
  return `${tenantId.length}:${tenantId}|${projectId.length}:${projectId}`;
}

export interface UpgradeHandle {
  readonly server: WebSocketLike;
  readonly response: () => Response;
}

export interface LiveDeps {
  readonly upgrade: () => UpgradeHandle;
}

type WsGlobals = { WebSocketPair?: new () => { 0: WebSocketLike; 1: WebSocketLike } };

function workersUpgrade(): UpgradeHandle {
  const Pair = (globalThis as WsGlobals).WebSocketPair;
  if (!Pair) throw new Error("WebSocketPair is not available in this runtime");
  const pair = new Pair();
  return { server: pair[1], response: () => new Response(null, { status: 101, webSocket: pair[0] } as ResponseInit) };
}

interface Attachment {
  readonly s: string;
  readonly g: number;
}

export class LiveDO {
  private readonly deps: LiveDeps;

  constructor(
    private readonly state: DurableObjectStateLike,
    _env: LawhEnv,
    deps: Partial<LiveDeps> = {},
  ) {
    this.deps = { upgrade: deps.upgrade ?? workersUpgrade };
    this.state.storage.sql.exec(`CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL)`);
  }

  private meta(k: string): string | null {
    const r = this.state.storage.sql.exec<{ v: string }>(`SELECT v FROM meta WHERE k = ?`, k).toArray()[0];
    return r ? r.v : null;
  }

  private setMeta(k: string, v: string): void {
    this.state.storage.sql.exec(`INSERT INTO meta (k, v) VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v`, k, v);
  }

  get fence(): number {
    return Number(this.meta("fence") ?? "0");
  }

  /** Binds the object to one (tenant, project) on first use; any other route is a 404. */
  private bind(request: Request): boolean {
    const name = liveObjectName(request.headers.get(INTERNAL.tenant) ?? "", request.headers.get(INTERNAL.project) ?? "");
    const bound = this.meta("name");
    if (bound === null) {
      this.setMeta("name", name);
      return true;
    }
    return bound === name;
  }

  async fetch(request: Request): Promise<Response> {
    if (!this.bind(request)) return fail("NOT_FOUND");
    const path = new URL(request.url).pathname;
    if (path === "/connect") {
      const subject = request.headers.get(INTERNAL.subject) ?? "";
      const generation = Number(request.headers.get(INTERNAL.generation) ?? "-1");
      if (!subject || !Number.isSafeInteger(generation) || generation < this.fence) return fail("NOT_FOUND");
      const { server, response } = this.deps.upgrade();
      const attachment: Attachment = { s: subject, g: generation };
      server.serializeAttachment(attachment);
      this.state.acceptWebSocket(server, [`g:${generation}`]);
      return response();
    }
    const body = await readJson(request, 4096);
    if (!body) return fail("BAD_REQUEST");
    if (path === "/fence") {
      const g = body["grantGeneration"];
      if (typeof g !== "number" || !Number.isSafeInteger(g)) return fail("BAD_REQUEST");
      const fence = Math.max(this.fence, g);
      this.setMeta("fence", String(fence));
      let closed = 0;
      for (const ws of this.state.getWebSockets()) {
        const a = ws.deserializeAttachment() as Attachment | null;
        if (!a || a.g < fence) {
          ws.close(REVOKED_CLOSE, "revoked");
          closed += 1;
        }
      }
      return json({ fence, closed });
    }
    if (path === "/hint") {
      const seq = body["seq"];
      if (typeof seq !== "number" || !Number.isSafeInteger(seq)) return fail("BAD_REQUEST");
      const msg = JSON.stringify({ type: "hint", seq });
      let sent = 0;
      for (const ws of this.state.getWebSockets()) {
        const a = ws.deserializeAttachment() as Attachment | null;
        if (a && a.g >= this.fence) {
          ws.send(msg);
          sent += 1;
        }
      }
      return json({ sent });
    }
    return fail("NOT_FOUND");
  }

  /** Clients may only ping; anything else is ignored (never echoed). */
  webSocketMessage(ws: WebSocketLike, message: string | ArrayBuffer): void {
    if (message === "ping") ws.send("pong");
  }

  webSocketClose(ws: WebSocketLike, code: number): void {
    ws.close(code === 1005 ? 1000 : code, "closed");
  }
}
