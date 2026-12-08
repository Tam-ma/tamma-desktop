/**
 * Per-tenant SQLite Durable Object (`idFromName(tenantId)`). It is the hosted catalog for
 * one workspace: members, projects, pages, versions, decisions (append-only answers with
 * compare-and-set), comments and the grant generation that fences signed links and live
 * sockets. It is reachable only through internal calls from the app / content Workers and
 * binds itself to the first tenant id it serves; a mismatching tenant header is a 404.
 *
 * Data protection: every page records its last activity, and the object's alarm purges a
 * page (rows and R2 blobs) 365 days after it (`RETENTION_MS`). `export` returns everything
 * the workspace holds; `erase` / `erase_account` hard-delete rows and blobs. Each export,
 * erasure and purge leaves one content-free row in `audit` (action, how, when, counts).
 *
 * Crypto-shredding (`sealed.ts`): answer notes, comment bodies, the person-identifying part of
 * every feed entry and every idempotency receipt are sealed under the key of the account they
 * belong to (`data_keys`, wrapped by the workspace key). Erasing an account deletes its key and
 * its rows; erasing a workspace deletes every key and every row.
 */

import { fail, json, readJson } from "./http.js";
import { scanSecrets } from "./manifest.js";
import { ID, newId } from "./ids.js";
import { isTenantBlobKey, ScopedBucket } from "./r2-paths.js";
import { importDataKey, open as openSealed, openBytes, seal, sealBytes, tenantKek } from "./sealed.js";
import type { DurableObjectStateLike, LawhEnv, SqlRow, SqlValue } from "./runtime.js";

export const INTERNAL_TENANT = "x-lawh-internal-tenant";

export const ROLES = ["viewer", "commenter", "decider", "manager", "admin", "owner"] as const;
export type Role = (typeof ROLES)[number];

function rank(role: string | null): number {
  return role === null ? -1 : ROLES.indexOf(role as Role);
}

/** Hosted pages are kept for 12 months (365 days) after their last activity, then purged. */
export const RETENTION_MS = 365 * 24 * 60 * 60 * 1000;
/** Retry delay for blob deletes that failed during an erasure or purge. */
const BLOB_RETRY_MS = 60 * 60 * 1000;

const STAGED_PUBLISH_GRACE_MS = 15 * 60 * 1000;
const ABORTED_PUBLISH_TTL_MS = 24 * 60 * 60 * 1000;
const MAX_ABORTED_PUBLISHES = 1000;

const SCHEMA = [
  `CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS members (account TEXT PRIMARY KEY, role TEXT NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS projects (project_id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE)`,
  `CREATE TABLE IF NOT EXISTS pages (page_id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(project_id),
     slug TEXT NOT NULL, current_version INTEGER NOT NULL, UNIQUE(project_id, slug))`,
  `CREATE TABLE IF NOT EXISTS versions (page_id TEXT NOT NULL REFERENCES pages(page_id), version INTEGER NOT NULL,
     state TEXT NOT NULL, PRIMARY KEY(page_id, version))`,
  `CREATE TABLE IF NOT EXISTS files (page_id TEXT NOT NULL, version INTEGER NOT NULL, path TEXT NOT NULL, r2_key TEXT NOT NULL,
     mime TEXT NOT NULL, size INTEGER NOT NULL, sha256 TEXT NOT NULL, PRIMARY KEY(page_id, version, path))`,
  `CREATE INDEX IF NOT EXISTS files_r2_key ON files(r2_key)`,
  `CREATE TABLE IF NOT EXISTS pending_blob_deletes (
     r2_key TEXT PRIMARY KEY,
     created_at INTEGER NOT NULL,
     publish_id TEXT,
     eligible_at INTEGER NOT NULL DEFAULT 0,
     attempts INTEGER NOT NULL DEFAULT 0,
     last_attempt_at INTEGER NOT NULL DEFAULT 0
   )`,
  `CREATE TABLE IF NOT EXISTS aborted_publishes (publish_id TEXT PRIMARY KEY, aborted_at INTEGER NOT NULL)`,
  `CREATE INDEX IF NOT EXISTS aborted_publishes_at ON aborted_publishes(aborted_at)`,
  `CREATE TABLE IF NOT EXISTS decisions (decision_id TEXT PRIMARY KEY, page_id TEXT NOT NULL, key TEXT NOT NULL, question TEXT NOT NULL,
     options TEXT NOT NULL, answer_seq INTEGER NOT NULL DEFAULT 0, settled_option TEXT, UNIQUE(page_id, key))`,
  `CREATE TABLE IF NOT EXISTS answers (answer_id TEXT PRIMARY KEY, decision_id TEXT NOT NULL, account TEXT NOT NULL,
     option_id TEXT NOT NULL, seq INTEGER NOT NULL, created_at INTEGER NOT NULL)`,
  `CREATE TRIGGER IF NOT EXISTS answers_no_update BEFORE UPDATE ON answers BEGIN SELECT RAISE(ABORT, 'append-only'); END`,
  `CREATE TRIGGER IF NOT EXISTS answers_no_delete BEFORE DELETE ON answers BEGIN SELECT RAISE(ABORT, 'append-only'); END`,
  `CREATE TABLE IF NOT EXISTS comments (comment_id TEXT PRIMARY KEY, page_id TEXT NOT NULL, section_id TEXT, account TEXT NOT NULL,
     body TEXT NOT NULL, created_at INTEGER NOT NULL)`,
  // Hosted sync (Desktop <-> web): a monotonic per-tenant change feed. AUTOINCREMENT never
  // reuses a sequence number, so a cursor can never skip or repeat a change.
  `CREATE TABLE IF NOT EXISTS events (seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, project TEXT NOT NULL,
     page TEXT NOT NULL, data TEXT NOT NULL, created_at INTEGER NOT NULL)`,
  // Idempotency receipts for API writes (Desktop retries after a lost reply never duplicate).
  `CREATE TABLE IF NOT EXISTS receipts (account TEXT NOT NULL, op TEXT NOT NULL, key TEXT NOT NULL, digest TEXT NOT NULL,
     response TEXT NOT NULL, created_at INTEGER NOT NULL, ids TEXT NOT NULL DEFAULT '{}', PRIMARY KEY (account, op, key))`,
  // One-time browser sign-in handoffs (only the SHA-256 of the code is stored).
  `CREATE TABLE IF NOT EXISTS handoffs (code_hash TEXT PRIMARY KEY, account TEXT NOT NULL, next TEXT NOT NULL,
     expires_at INTEGER NOT NULL, used INTEGER NOT NULL DEFAULT 0)`,
  // Seen DPoP proof ids (replay fence) until their acceptance window closes.
  `CREATE TABLE IF NOT EXISTS dpop_jtis (jti TEXT PRIMARY KEY, expires_at INTEGER NOT NULL)`,
  // Seat accounts an admin removed: verified seats of the workspace never silently rejoin.
  `CREATE TABLE IF NOT EXISTS removed_accounts (account TEXT PRIMARY KEY, removed_at INTEGER NOT NULL)`,
  // Data keys for crypto-shredding: `workspace` (wrapped by the seed-derived tenant key) and
  // `account:<id>` (wrapped by the workspace key). Deleting a row makes its data unreadable.
  `CREATE TABLE IF NOT EXISTS data_keys (scope TEXT PRIMARY KEY, wrapped TEXT NOT NULL, created_at INTEGER NOT NULL)`,
  // Content-free record of every export, erasure and retention purge (no ids, names or text).
  `CREATE TABLE IF NOT EXISTS audit (seq INTEGER PRIMARY KEY AUTOINCREMENT, action TEXT NOT NULL, via TEXT NOT NULL,
     at INTEGER NOT NULL, counts TEXT NOT NULL)`,
];

const ANSWER_GUARDS = [
  `CREATE TRIGGER IF NOT EXISTS answers_no_update BEFORE UPDATE ON answers BEGIN SELECT RAISE(ABORT, 'append-only'); END`,
  `CREATE TRIGGER IF NOT EXISTS answers_no_delete BEFORE DELETE ON answers BEGIN SELECT RAISE(ABORT, 'append-only'); END`,
];

/** Ops that change page activity or leave blobs to delete (the retention alarm is re-armed after them). */
const ALARM_OPS = new Set(["publish", "answer", "comment", "erase", "erase_account"]);

/** Role a verified seat of the same Tamma workspace gets on first sign-in (the first one owns it). */
export const SEAT_DEFAULT_ROLE: Role = "manager";
const HANDOFF_TTL_MS = 2 * 60 * 1000;
const MAX_EVENTS_PAGE = 200;

/** A stored idempotency receipt: the sealed person part and the plain ids and counters. */
interface StoredReceipt {
  response: string;
  ids: string;
}

interface DecisionWording {
  readonly question: string;
  readonly context: string;
  readonly options: { readonly id: string; readonly label: string; readonly detail: string; readonly recommended?: boolean }[];
}

/** The secret-scanner class of any of these texts (`LAWH.SECRET.<CLASS>`), or null. */
export function secretReason(...texts: readonly string[]): string | null {
  const cls = scanSecrets(new TextEncoder().encode(texts.join("\n")));
  return cls ? `LAWH.SECRET.${cls.toUpperCase()}` : null;
}

/** Every person-written string of a manifest's decisions (question, context, option wording). */
export function decisionTexts(decisions: readonly unknown[]): string[] {
  const out: string[] = [];
  const walk = (v: unknown, depth: number): void => {
    if (depth > 4) return;
    if (typeof v === "string") out.push(v);
    else if (Array.isArray(v)) for (const x of v) walk(x, depth + 1);
    else if (typeof v === "object" && v !== null) for (const x of Object.values(v)) walk(x, depth + 1);
  };
  walk(decisions, 0);
  return out;
}

/** One manifest decision: options are ids or `{id, label, detail}` objects (labels for the web UI). */
function parseDecision(d: unknown): (DecisionWording & { key: string }) | null {
  if (typeof d !== "object" || d === null) return null;
  const spec = d as Record<string, unknown>;
  const key = text(spec["key"], 64);
  const question = text(spec["question"], 500);
  const context = typeof spec["context"] === "string" ? spec["context"].slice(0, 4000) : "";
  const options: DecisionWording["options"] = [];
  const seen = new Set<string>();
  for (const o of Array.isArray(spec["options"]) ? spec["options"] : []) {
    const rec = typeof o === "string" ? { id: o } : typeof o === "object" && o !== null ? (o as Record<string, unknown>) : null;
    const id = rec?.["id"];
    if (typeof id !== "string" || !ID.test(id) || seen.has(id)) continue;
    seen.add(id);
    const label = typeof rec?.["label"] === "string" && rec["label"].length > 0 ? rec["label"].slice(0, 200) : id;
    const detail = typeof rec?.["detail"] === "string" ? rec["detail"].slice(0, 2000) : "";
    options.push({ id, label, detail, ...(rec?.["recommended"] === true ? { recommended: true } : {}) });
  }
  if (!key || !question || options.length === 0) return null;
  return { key, question, context, options };
}

export interface TenantDeps {
  readonly now: () => number;
}

async function sha256Hex(text: string): Promise<string> {
  const d = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
  return Array.from(d, (b) => b.toString(16).padStart(2, "0")).join("");
}

function str(v: SqlValue | undefined): string {
  return typeof v === "string" ? v : String(v ?? "");
}

function num(v: SqlValue | undefined): number {
  return typeof v === "number" ? v : Number(v ?? 0);
}

function text(v: unknown, max: number): string | null {
  return typeof v === "string" && v.length > 0 && v.length <= max ? v : null;
}

export class TenantDO {
  private readonly deps: TenantDeps;

  constructor(
    private readonly state: DurableObjectStateLike,
    private readonly env: LawhEnv,
    deps: Partial<TenantDeps> = {},
  ) {
    this.deps = { now: deps.now ?? (() => Date.now()) };
    for (const s of SCHEMA) this.sql(s);
    this.migratePendingBlobDeletes();
    this.migrateSync();
  }

  /** Columns added for hosted sync on tenants created before it. */
  private migrateSync(): void {
    const has = (table: string) => new Set(this.sql(`SELECT name FROM pragma_table_info('${table}')`).map((r) => str(r["name"])));
    const decisions = has("decisions");
    if (!decisions.has("wording")) this.sql(`ALTER TABLE decisions ADD COLUMN wording TEXT`);
    const answers = has("answers");
    if (!answers.has("notes")) this.sql(`ALTER TABLE answers ADD COLUMN notes TEXT NOT NULL DEFAULT ''`);
    const comments = has("comments");
    if (!comments.has("client_id")) this.sql(`ALTER TABLE comments ADD COLUMN client_id TEXT`);
    this.sql(`CREATE UNIQUE INDEX IF NOT EXISTS comments_client ON comments(account, client_id) WHERE client_id IS NOT NULL`);
    const events = has("events");
    if (!events.has("actor")) this.sql(`ALTER TABLE events ADD COLUMN actor TEXT`);
    if (!events.has("sealed")) this.sql(`ALTER TABLE events ADD COLUMN sealed TEXT`);
    // Receipts: `response` is only ever written sealed; ids and counters known only inside the
    // write's transaction go to `ids`.
    if (!has("receipts").has("ids")) this.sql(`ALTER TABLE receipts ADD COLUMN ids TEXT NOT NULL DEFAULT '{}'`);
    this.sql(`CREATE INDEX IF NOT EXISTS events_actor ON events(actor)`);
    const pages = has("pages");
    if (!pages.has("last_activity_at")) {
      // Pages that predate retention start their 12 months now.
      this.sql(`ALTER TABLE pages ADD COLUMN last_activity_at INTEGER NOT NULL DEFAULT 0`);
      this.sql(`UPDATE pages SET last_activity_at = ?`, this.deps.now());
    }
    const bound = this.meta("tenant_id");
    if (bound !== null && this.meta("blob_tenant") === null) this.setMeta("blob_tenant", bound);
  }

  private migratePendingBlobDeletes(): void {
    const cols = new Set(this.sql(`SELECT name FROM pragma_table_info('pending_blob_deletes')`).map((r) => str(r["name"])));
    if (!cols.has("publish_id")) this.sql(`ALTER TABLE pending_blob_deletes ADD COLUMN publish_id TEXT`);
    if (!cols.has("eligible_at")) this.sql(`ALTER TABLE pending_blob_deletes ADD COLUMN eligible_at INTEGER NOT NULL DEFAULT 0`);
    if (!cols.has("attempts")) this.sql(`ALTER TABLE pending_blob_deletes ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0`);
    if (!cols.has("last_attempt_at")) this.sql(`ALTER TABLE pending_blob_deletes ADD COLUMN last_attempt_at INTEGER NOT NULL DEFAULT 0`);
    this.sql(`CREATE INDEX IF NOT EXISTS pending_blob_deletes_publish_id ON pending_blob_deletes(publish_id)`);
    this.sql(`CREATE INDEX IF NOT EXISTS pending_blob_deletes_order ON pending_blob_deletes(attempts, r2_key)`);
  }

  private sql<T extends SqlRow>(q: string, ...b: unknown[]): T[] {
    return this.state.storage.sql.exec<T>(q, ...b).toArray();
  }

  private meta(k: string): string | null {
    const r = this.sql(`SELECT v FROM meta WHERE k = ?`, k)[0];
    return r ? str(r["v"]) : null;
  }

  private setMeta(k: string, v: string): void {
    this.sql(`INSERT INTO meta (k, v) VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v`, k, v);
  }

  private readonly keyCache = new Map<string, CryptoKey>();

  /** The data key of `scope` (`workspace` or `account:<id>`), created on first use when
   * `create`; null once it was erased (or the deployment seed is missing). */
  private async dataKey(scope: string, create: boolean): Promise<CryptoKey | null> {
    const cached = this.keyCache.get(scope);
    if (cached) return cached;
    const tenant = this.meta("tenant_id");
    if (tenant === null) return null;
    let parent: CryptoKey | null;
    try {
      parent = scope === "workspace" ? await tenantKek(this.env.LAWH_SEED_HEX, tenant) : await this.dataKey("workspace", create);
    } catch {
      return null;
    }
    if (!parent) return null;
    const aad = `${tenant}|key|${scope}`;
    let row = this.sql(`SELECT wrapped FROM data_keys WHERE scope = ?`, scope)[0];
    if (!row) {
      if (!create) return null;
      const wrapped = await sealBytes(parent, crypto.getRandomValues(new Uint8Array(32)), aad);
      this.sql(`INSERT INTO data_keys (scope, wrapped, created_at) VALUES (?, ?, ?) ON CONFLICT(scope) DO NOTHING`, scope, wrapped, this.deps.now());
      row = this.sql(`SELECT wrapped FROM data_keys WHERE scope = ?`, scope)[0];
      if (!row) return null;
    }
    const raw = await openBytes(parent, str(row["wrapped"]), aad);
    if (!raw) return null;
    const key = await importDataKey(raw);
    this.keyCache.set(scope, key);
    return key;
  }

  private aad(scope: string, purpose: string): string {
    return `${this.meta("tenant_id") ?? ""}|${scope}|${purpose}`;
  }

  /** Seals `plain` under `account`'s key. A key is only ever created for a current member, so
   * a write racing an erasure can never bring an erased account's key back. */
  private async sealFor(account: string, purpose: string, plain: string): Promise<string> {
    const key = await this.dataKey(`account:${account}`, this.role(account) !== null);
    if (!key) throw new Error("data key unavailable");
    return seal(key, plain, this.aad(`account:${account}`, purpose));
  }

  /** Opens a value sealed for `account`; "" once the account's key was erased. */
  private async openFor(account: string, purpose: string, value: string): Promise<string> {
    const key = await this.dataKey(`account:${account}`, false);
    return (await openSealed(key, value, this.aad(`account:${account}`, purpose))) ?? "";
  }

  /** A feed row as the API returns it: plaintext fields plus the opened sealed part. */
  private async feedRow(r: SqlRow): Promise<Record<string, unknown>> {
    const data = JSON.parse(str(r["data"])) as Record<string, unknown>;
    const actor = r["actor"] === null || r["actor"] === undefined ? null : str(r["actor"]);
    if (actor !== null && typeof r["sealed"] === "string") {
      const opened = await this.openFor(actor, "event", r["sealed"]);
      if (opened) Object.assign(data, JSON.parse(opened) as Record<string, unknown>);
    }
    return { seq: num(r["seq"]), kind: str(r["kind"]), project: str(r["project"]), page: str(r["page"]), at: num(r["created_at"]), ...data };
  }

  get grantGeneration(): number {
    return Number(this.meta("grant_generation") ?? "0");
  }

  private role(account: unknown): string | null {
    if (typeof account !== "string") return null;
    const r = this.sql(`SELECT role FROM members WHERE account = ?`, account)[0];
    return r ? str(r["role"]) : null;
  }

  private page(projectSlug: unknown, pageSlug: unknown): { pageId: string; projectId: string; version: number } | null {
    if (typeof projectSlug !== "string" || typeof pageSlug !== "string") return null;
    const r = this.sql(
      `SELECT p.page_id, p.project_id, p.current_version FROM pages p JOIN projects j ON j.project_id = p.project_id
       WHERE j.slug = ? AND p.slug = ?`,
      projectSlug,
      pageSlug,
    )[0];
    return r ? { pageId: str(r["page_id"]), projectId: str(r["project_id"]), version: num(r["current_version"]) } : null;
  }

  async fetch(request: Request): Promise<Response> {
    const tenant = request.headers.get(INTERNAL_TENANT);
    if (!tenant || !ID.test(tenant)) return fail("NOT_FOUND");
    const bound = this.meta("tenant_id");
    if (bound !== null && bound !== tenant) return fail("NOT_FOUND");
    const body = await readJson(request, 512 * 1024);
    if (!body) return fail("BAD_REQUEST");
    const op = body["op"];
    if (op === "seat_login") return this.seatLogin(tenant, bound, body);
    if (op === "provision") {
      if (bound !== null) return fail("CONFLICT");
      const owner = text(body["owner"], 64);
      if (!owner) return fail("BAD_REQUEST");
      this.state.storage.transactionSync(() => {
        this.bind(tenant);
        this.sql(`INSERT INTO members (account, role) VALUES (?, 'owner')`, owner);
      });
      return json({ tenantId: tenant, grantGeneration: this.grantGeneration });
    }
    if (op === "erase_system") return this.erase(tenant, "system");
    if (op === "erase_account_system") return this.eraseAccount(tenant, body["target"], "system");
    if (bound === null) return fail("NOT_FOUND");
    const account = body["account"];
    const role = this.role(account);
    const res = await this.dispatch(op, tenant, role, account, body);
    if (typeof op === "string" && ALARM_OPS.has(op) && res.ok) await this.ensureAlarm();
    return res;
  }

  private async dispatch(op: unknown, tenant: string, role: string | null, account: unknown, body: Record<string, unknown>): Promise<Response> {
    switch (op) {
      case "export":
        return await this.exportAll(tenant, role);
      case "erase":
        // Deleting the whole workspace is for its owner or an admin.
        return rank(role) < rank("admin") ? fail("NOT_FOUND") : this.erase(tenant, "member");
      case "erase_account":
        return role === null ? fail("NOT_FOUND") : this.eraseAccount(tenant, account, "member");
      case "member_set":
        return this.memberSet(role, body);
      case "can_publish":
        return await this.canPublish(tenant, role, body);
      case "publish":
        return await this.publish(role, body);
      case "abort_publish":
        return this.abortPublish(tenant, body);
      case "enqueue_blob_deletes":
        return this.enqueueBlobDeletes(tenant, body);
      case "pending_blob_deletes":
        return this.pendingBlobDeletes(tenant, body);
      case "ack_blob_deletes":
        return this.ackBlobDeletes(tenant, body);
      case "nack_blob_deletes":
        return this.nackBlobDeletes(tenant, body);
      case "page":
        return await this.readPage(role, body);
      case "answer":
        return await this.answer(role, String(account), body);
      case "comment":
        return await this.comment(role, String(account), body);
      case "live_access":
        return this.liveAccess(role, body);
      case "content_access":
        return this.contentAccess(body);
      case "events":
        return await this.events(role, body);
      case "feed_access":
        return rank(role) < rank("viewer") ? fail("NOT_FOUND") : json({ grantGeneration: this.grantGeneration });
      case "inbox":
        return this.inbox(role, String(account));
      case "web_page":
        return await this.webPage(role, String(account), body);
      case "handoff_create":
        return this.handoffCreate(role, String(account), body);
      case "handoff_redeem":
        return this.handoffRedeem(body);
      default:
        return fail("BAD_REQUEST");
    }
  }

  /** Binds the object to its tenant. A re-provision after an erasure keeps the higher grant
   * generation and key epoch, so links and sockets from before the erasure never verify again. */
  private bind(tenant: string): void {
    this.setMeta("tenant_id", tenant);
    this.setMeta("blob_tenant", tenant);
    if (this.meta("grant_generation") === null) this.setMeta("grant_generation", "1");
    if (this.meta("key_epoch") === null) this.setMeta("key_epoch", "1");
  }

  /** Records activity on a page (its 12-month retention restarts). */
  private touch(pageId: string, now: number): void {
    this.sql(`UPDATE pages SET last_activity_at = ? WHERE page_id = ?`, now, pageId);
  }

  private audit(action: string, via: "member" | "system", counts: Record<string, number>, now: number): void {
    this.sql(`INSERT INTO audit (action, via, at, counts) VALUES (?, ?, ?, ?)`, action, via, now, JSON.stringify(counts));
  }

  /** Runs `fn` with the append-only answer guards lifted (erasure and retention only). */
  private withoutAnswerGuards<T>(fn: () => T): T {
    this.sql(`DROP TRIGGER IF EXISTS answers_no_update`);
    this.sql(`DROP TRIGGER IF EXISTS answers_no_delete`);
    try {
      return fn();
    } finally {
      for (const g of ANSWER_GUARDS) this.sql(g);
    }
  }

  private count(q: string, ...b: unknown[]): number {
    return num(this.sql(q, ...b)[0]?.["n"]);
  }

  /** Everything the workspace holds, for a member (viewer+). Blob keys stay internal: the app
   * Worker swaps them for the file bytes. */
  private async exportAll(tenant: string, role: string | null): Promise<Response> {
    if (rank(role) < rank("viewer")) return fail("NOT_FOUND");
    const now = this.deps.now();
    const rows = this.sql(
      `SELECT p.page_id, p.slug, j.slug AS project, p.current_version, p.last_activity_at FROM pages p
       JOIN projects j ON j.project_id = p.project_id ORDER BY j.slug, p.slug`,
    );
    const pages = [];
    for (const p of rows) {
      const pageId = p["page_id"];
      const decisionRows = this.sql(`SELECT decision_id, key, question, options, wording, answer_seq, settled_option FROM decisions WHERE page_id = ? ORDER BY key`, pageId);
      const decisions = [];
      for (const d of decisionRows) {
        const options = JSON.parse(str(d["options"])) as string[];
        const { context, labels } = this.wordingOf(d, options);
        decisions.push({
          key: str(d["key"]),
          question: str(d["question"]),
          context,
          options: labels,
          answerSeq: num(d["answer_seq"]),
          settledOption: d["settled_option"] === null ? null : str(d["settled_option"]),
          answers: (await this.answerHistory(d["decision_id"], 100_000)).reverse(),
        });
      }
      pages.push({
        project: str(p["project"]),
        page: str(p["slug"]),
        currentVersion: num(p["current_version"]),
        lastActivityAt: num(p["last_activity_at"]),
        expiresAt: num(p["last_activity_at"]) + RETENTION_MS,
        versions: this.sql(`SELECT version, state FROM versions WHERE page_id = ? ORDER BY version`, pageId).map((v) => ({
          version: num(v["version"]),
          state: str(v["state"]),
          files: this.sql(`SELECT path, r2_key, mime, size, sha256 FROM files WHERE page_id = ? AND version = ? ORDER BY path`, pageId, v["version"]).map((f) => ({
            path: str(f["path"]), r2Key: str(f["r2_key"]), mime: str(f["mime"]), size: num(f["size"]), sha256: str(f["sha256"]),
          })),
        })),
        decisions,
        comments: (await this.pageComments(str(pageId), 100_000)).map(({ author, untrusted: _u, ...c }) => ({ ...c, account: author })),
      });
    }
    const members = this.sql(`SELECT account, role FROM members ORDER BY account`).map((m) => ({ account: str(m["account"]), role: str(m["role"]) }));
    const events = [];
    for (const e of this.sql(`SELECT seq, kind, project, page, data, created_at, actor, sealed FROM events ORDER BY seq`)) events.push(await this.feedRow(e));
    const receipts = [];
    for (const r of this.sql(`SELECT account, op, key, response, ids, created_at FROM receipts ORDER BY created_at, account, op, key`)) {
      const account = str(r["account"]);
      receipts.push({ account, op: str(r["op"]), key: str(r["key"]), at: num(r["created_at"]), response: await this.openReceipt(account, str(r["op"]), str(r["key"]), { response: str(r["response"]), ids: str(r["ids"] ?? "{}") }) });
    }
    this.state.storage.transactionSync(() => this.audit("export", "member", { pages: pages.length }, now));
    const audit = this.sql(`SELECT action, via, at, counts FROM audit ORDER BY seq`).map((a) => ({
      action: str(a["action"]), via: str(a["via"]), at: num(a["at"]), counts: JSON.parse(str(a["counts"])) as Record<string, number>,
    }));
    return json({ format: "tamma-lawh-export/v1", tenantId: tenant, exportedAt: now, retentionDays: RETENTION_MS / 86_400_000, members, pages, events, receipts, audit });
  }

  /** Hard-deletes every row of the workspace and every blob under its R2 prefix. Only the
   * content-free audit trail and the fencing counters stay; the next sign-in starts afresh. */
  private async erase(tenant: string, via: "member" | "system"): Promise<Response> {
    const now = this.deps.now();
    // `data_keys` goes too: whatever might survive of a sealed row can never be opened again.
    const tables = ["answers", "comments", "decisions", "files", "versions", "pages", "projects", "events", "receipts", "handoffs", "members", "removed_accounts", "aborted_publishes", "data_keys"];
    const out = this.state.storage.transactionSync(() => {
      const counts: Record<string, number> = {};
      for (const t of ["pages", "decisions", "answers", "comments", "files"]) counts[t] = this.count(`SELECT COUNT(*) AS n FROM ${t}`);
      const projectIds = this.sql(`SELECT project_id FROM projects`).map((r) => str(r["project_id"]));
      this.withoutAnswerGuards(() => {
        for (const t of tables) this.sql(`DELETE FROM ${t}`);
      });
      this.sql(`DELETE FROM pending_blob_deletes`);
      this.sql(`DELETE FROM meta WHERE k = 'tenant_id'`);
      this.setMeta("grant_generation", String(this.grantGeneration + 1));
      this.setMeta("key_epoch", String(Number(this.meta("key_epoch") ?? "1") + 1));
      this.setMeta("blob_tenant", tenant);
      this.audit("erase_workspace", via, counts, now);
      return { counts, projectIds };
    });
    this.keyCache.clear();
    const blobs = await this.deleteTenantBlobs(tenant, null, now);
    await this.ensureAlarm();
    return json({ erased: true, ...out, grantGeneration: this.grantGeneration, blobsDeleted: blobs.deleted, blobsPending: blobs.pending });
  }

  /** Removes one person from the workspace with every answer, comment, receipt and feed entry
   * they made. The last member leaving erases the whole workspace. */
  private async eraseAccount(tenant: string, target: unknown, via: "member" | "system"): Promise<Response> {
    if (typeof target !== "string" || !/^[a-z0-9_.-]{1,64}$/.test(target)) return fail("BAD_REQUEST");
    if (this.meta("tenant_id") === null) return json({ erased: true, workspace: false, counts: {}, projectIds: [] });
    const others = this.count(`SELECT COUNT(*) AS n FROM members WHERE account != ?`, target);
    if (others === 0) return this.erase(tenant, via);
    const now = this.deps.now();
    const out = this.state.storage.transactionSync(() => {
      const counts = {
        answers: this.count(`SELECT COUNT(*) AS n FROM answers WHERE account = ?`, target),
        comments: this.count(`SELECT COUNT(*) AS n FROM comments WHERE account = ?`, target),
      };
      const decisions = this.sql(`SELECT DISTINCT decision_id FROM answers WHERE account = ?`, target).map((r) => r["decision_id"]);
      this.withoutAnswerGuards(() => this.sql(`DELETE FROM answers WHERE account = ?`, target));
      for (const d of decisions) {
        // The decision keeps its CAS counter; its outcome falls back to the latest remaining answer.
        const latest = this.sql(`SELECT option_id FROM answers WHERE decision_id = ? ORDER BY seq DESC LIMIT 1`, d)[0];
        this.sql(`UPDATE decisions SET settled_option = ? WHERE decision_id = ?`, latest ? str(latest["option_id"]) : null, d);
      }
      this.sql(`DELETE FROM comments WHERE account = ?`, target);
      this.sql(`DELETE FROM events WHERE actor = ? OR json_extract(data, '$.account') = ?`, target, target);
      this.sql(`DELETE FROM receipts WHERE account = ?`, target);
      this.sql(`DELETE FROM handoffs WHERE account = ?`, target);
      this.sql(`DELETE FROM members WHERE account = ?`, target);
      this.sql(`DELETE FROM removed_accounts WHERE account = ?`, target);
      // Crypto-shredding: the account's key goes with its rows.
      this.sql(`DELETE FROM data_keys WHERE scope = ?`, `account:${target}`);
      this.setMeta("grant_generation", String(this.grantGeneration + 1));
      this.audit("erase_account", via, counts, now);
      return { counts, projectIds: this.sql(`SELECT project_id FROM projects`).map((r) => str(r["project_id"])) };
    });
    this.keyCache.delete(`account:${target}`);
    return json({ erased: true, workspace: false, ...out, grantGeneration: this.grantGeneration });
  }

  /** Deletes `keys` (or, when null, every object under the tenant prefix) from R2. Failures go
   * to the delete queue that the alarm retries. */
  private async deleteTenantBlobs(tenant: string, keys: readonly string[] | null, now: number): Promise<{ deleted: number; pending: number }> {
    const bucket = new ScopedBucket(this.env.BLOBS, tenant);
    let all: readonly string[];
    try {
      all = keys ?? (await bucket.list());
    } catch {
      // Listing failed: the alarm sweeps the whole prefix again.
      this.setMeta("sweep_prefix", "1");
      return { deleted: 0, pending: 1 };
    }
    const results = await Promise.allSettled(all.map((k) => bucket.delete(k)));
    const failed = all.filter((_, i) => results[i]?.status !== "fulfilled");
    if (failed.length > 0) {
      this.state.storage.transactionSync(() => {
        for (const k of failed) {
          this.sql(
            `INSERT INTO pending_blob_deletes (r2_key, created_at, publish_id, eligible_at, attempts, last_attempt_at)
             VALUES (?, ?, NULL, 0, 1, ?) ON CONFLICT(r2_key) DO UPDATE SET eligible_at = 0`,
            k, now, now,
          );
        }
      });
    }
    return { deleted: all.length - failed.length, pending: failed.length };
  }

  /** Pages untouched for 365 days: rows (page, versions, files, decisions, answers, comments,
   * feed entries) and blobs are hard-deleted. Returns the number of pages purged. */
  async purgeExpired(now: number): Promise<number> {
    const tenant = this.meta("blob_tenant");
    if (tenant === null) return 0;
    // Receipts only serve retries; past retention they go regardless of their page. Expired
    // sign-in codes and replay fences go too.
    this.state.storage.transactionSync(() => {
      this.sql(`DELETE FROM receipts WHERE created_at <= ?`, now - RETENTION_MS);
      this.sql(`DELETE FROM handoffs WHERE expires_at < ?`, now);
      this.sql(`DELETE FROM dpop_jtis WHERE expires_at < ?`, now);
    });
    const expired = this.sql(
      `SELECT p.page_id, p.slug, j.slug AS project FROM pages p JOIN projects j ON j.project_id = p.project_id WHERE p.last_activity_at <= ?`,
      now - RETENTION_MS,
    );
    if (expired.length === 0) return 0;
    const keys = this.state.storage.transactionSync(() => {
      const keys: string[] = [];
      const counts = { pages: expired.length, decisions: 0, answers: 0, comments: 0, files: 0 };
      this.withoutAnswerGuards(() => {
        for (const p of expired) {
          const id = p["page_id"];
          for (const f of this.sql(`SELECT r2_key FROM files WHERE page_id = ?`, id)) keys.push(str(f["r2_key"]));
          counts.files += this.count(`SELECT COUNT(*) AS n FROM files WHERE page_id = ?`, id);
          counts.decisions += this.count(`SELECT COUNT(*) AS n FROM decisions WHERE page_id = ?`, id);
          counts.answers += this.count(`SELECT COUNT(*) AS n FROM answers WHERE decision_id IN (SELECT decision_id FROM decisions WHERE page_id = ?)`, id);
          counts.comments += this.count(`SELECT COUNT(*) AS n FROM comments WHERE page_id = ?`, id);
          this.sql(`DELETE FROM answers WHERE decision_id IN (SELECT decision_id FROM decisions WHERE page_id = ?)`, id);
          this.sql(`DELETE FROM decisions WHERE page_id = ?`, id);
          this.sql(`DELETE FROM comments WHERE page_id = ?`, id);
          this.sql(`DELETE FROM files WHERE page_id = ?`, id);
          this.sql(`DELETE FROM versions WHERE page_id = ?`, id);
          this.sql(`DELETE FROM events WHERE project = ? AND page = ?`, p["project"], p["slug"]);
          this.sql(`DELETE FROM pages WHERE page_id = ?`, id);
        }
      });
      this.sql(`DELETE FROM projects WHERE project_id NOT IN (SELECT project_id FROM pages)`);
      this.audit("retention_purge", "system", counts, now);
      // A blob still referenced by a surviving page is never deleted.
      const live = this.committedKeySet(keys);
      return keys.filter((k) => !live.has(k));
    });
    await this.deleteTenantBlobs(tenant, keys, now);
    return expired.length;
  }

  /** Retries queued blob deletes that no committed file references (erasure / purge leftovers). */
  private async retryBlobDeletes(now: number): Promise<void> {
    const tenant = this.meta("blob_tenant");
    if (tenant === null) return;
    if (this.meta("sweep_prefix") !== null) {
      this.sql(`DELETE FROM meta WHERE k = 'sweep_prefix'`);
      if (this.meta("tenant_id") === null) {
        await this.deleteTenantBlobs(tenant, null, now);
        return;
      }
    }
    const queued = this.sql(`SELECT r2_key FROM pending_blob_deletes WHERE publish_id IS NULL AND eligible_at <= ? ORDER BY r2_key LIMIT 500`, now).map((r) => str(r["r2_key"]));
    if (queued.length === 0) return;
    const live = this.committedKeySet(queued);
    const todo = queued.filter((k) => !live.has(k));
    const bucket = new ScopedBucket(this.env.BLOBS, tenant);
    const results = await Promise.allSettled(todo.map((k) => bucket.delete(k)));
    this.state.storage.transactionSync(() => {
      todo.forEach((k, i) => {
        if (results[i]?.status === "fulfilled") this.sql(`DELETE FROM pending_blob_deletes WHERE r2_key = ?`, k);
        else this.sql(`UPDATE pending_blob_deletes SET attempts = attempts + 1, last_attempt_at = ? WHERE r2_key = ?`, now, k);
      });
      for (const k of live) this.sql(`DELETE FROM pending_blob_deletes WHERE r2_key = ?`, k);
    });
  }

  /** Arms the alarm for the earliest page expiry, or sooner when blob deletes wait for a retry. */
  async ensureAlarm(): Promise<void> {
    const now = this.deps.now();
    const oldest = this.sql(`SELECT MIN(last_activity_at) AS t FROM pages`)[0]?.["t"];
    const retry = this.meta("sweep_prefix") !== null || this.count(`SELECT COUNT(*) AS n FROM pending_blob_deletes WHERE publish_id IS NULL`) > 0;
    const candidates: number[] = [];
    if (oldest !== null && oldest !== undefined) candidates.push(num(oldest) + RETENTION_MS);
    if (retry) candidates.push(now + BLOB_RETRY_MS);
    if (candidates.length === 0) return;
    const next = Math.max(Math.min(...candidates), now + 1000);
    const current = await this.state.storage.getAlarm();
    if (current === null || current > next || current <= now) await this.state.storage.setAlarm(next);
  }

  /** Durable Object alarm: the retention purge and blob-delete retries. */
  async alarm(): Promise<void> {
    const now = this.deps.now();
    await this.purgeExpired(now);
    await this.retryBlobDeletes(now);
    await this.ensureAlarm();
  }

  private memberSet(role: string | null, body: Record<string, unknown>): Response {
    const target = text(body["target"], 64);
    const newRole = body["role"];
    if (rank(role) < rank("admin")) return fail("NOT_FOUND");
    if (!target || (newRole !== null && rank(String(newRole)) < 0)) return fail("BAD_REQUEST");
    const generation = this.state.storage.transactionSync(() => {
      if (newRole === null) {
        this.sql(`DELETE FROM members WHERE account = ?`, target);
        this.sql(`INSERT INTO removed_accounts (account, removed_at) VALUES (?, ?) ON CONFLICT(account) DO NOTHING`, target, this.deps.now());
      } else {
        this.sql(`INSERT INTO members (account, role) VALUES (?, ?) ON CONFLICT(account) DO UPDATE SET role = excluded.role`, target, newRole);
        this.sql(`DELETE FROM removed_accounts WHERE account = ?`, target);
      }
      const g = this.grantGeneration + 1;
      this.setMeta("grant_generation", String(g));
      return g;
    });
    const projects = this.sql(`SELECT project_id FROM projects ORDER BY project_id`).map((r) => str(r["project_id"]));
    return json({ grantGeneration: generation, projectIds: projects });
  }

  private async canPublish(tenant: string, role: string | null, body: Record<string, unknown>): Promise<Response> {
    if (rank(role) < rank("manager")) return fail("NOT_FOUND");
    let publishId: string | null = null;
    if (body["publishId"] !== undefined) {
      const parsed = text(body["publishId"], 64);
      if (!parsed || !ID.test(parsed)) return fail("BAD_REQUEST");
      publishId = parsed;
    }
    let stagedKeys: string[] = [];
    if (body["stagedKeys"] !== undefined) {
      const parsed = this.parseBlobKeys(tenant, body["stagedKeys"]);
      if (!parsed) return fail("BAD_REQUEST");
      if (parsed.length > 0 && publishId === null) return fail("BAD_REQUEST");
      stagedKeys = parsed;
    }
    const now = this.deps.now();
    const idem = body["idempotencyKey"] === undefined ? null : text(body["idempotencyKey"], 128);
    if (body["idempotencyKey"] !== undefined && !idem) return fail("BAD_REQUEST");
    if (idem !== null) {
      // A retried publish that already committed replays before any byte reaches R2.
      const project = text(body["project"], 64) ?? "";
      const page = text(body["page"], 64) ?? "";
      const prior = this.receipt(String(body["account"]), "publish", idem, JSON.stringify(["publish", project, page, body["requestDigest"] ?? null]));
      if (prior === "reused") return fail("CONFLICT", { reason: "RECEIPT_REUSED" });
      if (prior !== null) return json({ ok: true, replay: { ...(await this.openReceipt(String(body["account"]), "publish", idem, prior)), replayed: true } });
    }
    const out = this.state.storage.transactionSync(() => {
      if (publishId !== null) {
        const aborted = this.sql(`SELECT 1 FROM aborted_publishes WHERE publish_id = ?`, publishId)[0];
        if (aborted) return { aborted: true as const };
        if (stagedKeys.length > 0) {
          const committed = this.committedKeySet(stagedKeys);
          const eligibleAt = now + STAGED_PUBLISH_GRACE_MS;
          for (const k of stagedKeys) {
            if (committed.has(k)) continue;
            this.sql(
              `INSERT OR IGNORE INTO pending_blob_deletes (r2_key, created_at, publish_id, eligible_at, attempts, last_attempt_at)
               VALUES (?, ?, ?, ?, 0, 0)`,
              k,
              now,
              publishId,
              eligibleAt,
            );
          }
        }
      }
      return { aborted: false as const, hasPendingBlobDeletes: this.hasEligiblePendingBlobDeletes(now) };
    });
    if (out.aborted) return fail("CONFLICT", { reason: "PUBLISH_ABORTED" });
    return json({ ok: true, hasPendingBlobDeletes: out.hasPendingBlobDeletes });
  }

  private async publish(role: string | null, body: Record<string, unknown>): Promise<Response> {
    if (rank(role) < rank("manager")) return fail("NOT_FOUND");
    let publishId: string | null = null;
    if (body["publishId"] !== undefined) {
      const parsed = text(body["publishId"], 64);
      if (!parsed || !ID.test(parsed)) return fail("BAD_REQUEST");
      publishId = parsed;
    }
    const now = this.deps.now();
    const project = text(body["project"], 64);
    const pageSlug = text(body["page"], 64);
    const files = body["files"];
    const decisions = Array.isArray(body["decisions"]) ? (body["decisions"] as unknown[]) : [];
    if (!project || !pageSlug || !ID.test(project) || !ID.test(pageSlug) || !Array.isArray(files)) {
      if (publishId !== null) this.state.storage.transactionSync(() => this.markPublishAborted(publishId, now));
      return fail("BAD_REQUEST");
    }
    // Decision wording is published content too: the secret scanner runs on it like on files.
    const decisionSecret = secretReason(...decisionTexts(decisions));
    if (decisionSecret) {
      if (publishId !== null) this.state.storage.transactionSync(() => this.markPublishAborted(publishId, now));
      return fail("UNPROCESSABLE", { reason: decisionSecret });
    }
    const account = String(body["account"]);
    const idem = body["idempotencyKey"] === undefined ? null : text(body["idempotencyKey"], 128);
    if (body["idempotencyKey"] !== undefined && !idem) return fail("BAD_REQUEST");
    const digest = idem === null ? "" : JSON.stringify(["publish", project, pageSlug, body["requestDigest"] ?? null]);
    const expected = body["expectedBaseVersion"];
    const versionSealed = await this.sealFor(account, "event", JSON.stringify({ account }));
    // A publish receipt holds ids and counters only; its sealed part is empty but still bound
    // to the account's key.
    const receiptSealed = idem === null ? "" : await this.sealReceipt(account, "publish", idem, {});
    const out = this.state.storage.transactionSync(() => {
      if (this.role(account) === null) return { gone: true as const };
      if (publishId !== null) {
        const aborted = this.sql(`SELECT 1 FROM aborted_publishes WHERE publish_id = ?`, publishId)[0];
        if (aborted) return { aborted: true as const };
      }
      if (idem !== null) {
        const prior = this.receipt(account, "publish", idem, digest);
        if (prior === "reused") return { reused: true as const };
        if (prior !== null) {
          // A retried publish whose first attempt committed: release this attempt's blobs.
          if (publishId !== null) this.markPublishAborted(publishId, now);
          return { replay: prior };
        }
      }
      let projectId = this.sql(`SELECT project_id FROM projects WHERE slug = ?`, project)[0]?.["project_id"];
      if (projectId === undefined) {
        projectId = newId("pj", now);
        this.sql(`INSERT INTO projects (project_id, slug) VALUES (?, ?)`, projectId, project);
      }
      const existing = this.page(project, pageSlug);
      const current = existing?.version ?? 0;
      if (typeof expected === "number" && expected !== current) {
        if (publishId !== null) this.markPublishAborted(publishId, now);
        return { conflict: current };
      }
      const pageId = existing?.pageId ?? newId("pg", now);
      const version = current + 1;
      if (existing) this.sql(`UPDATE pages SET current_version = ?, last_activity_at = ? WHERE page_id = ?`, version, now, pageId);
      else this.sql(`INSERT INTO pages (page_id, project_id, slug, current_version, last_activity_at) VALUES (?, ?, ?, 1, ?)`, pageId, projectId, pageSlug, now);
      this.sql(`INSERT INTO versions (page_id, version, state) VALUES (?, ?, 'active')`, pageId, version);
      const committedKeys: string[] = [];
      for (const f of files as Record<string, unknown>[]) {
        if (typeof f["r2Key"] === "string") committedKeys.push(f["r2Key"]);
        this.sql(`INSERT INTO files (page_id, version, path, r2_key, mime, size, sha256) VALUES (?, ?, ?, ?, ?, ?, ?)`,
          pageId, version, f["path"], f["r2Key"], f["mime"], f["size"], f["sha256"]);
      }
      if (publishId !== null) {
        this.sql(`DELETE FROM pending_blob_deletes WHERE publish_id = ?`, publishId);
      }
      this.deletePendingBlobRows(committedKeys);
      const resolvedDecisions = new Map<string, DecisionWording & { key: string }>();
      for (const d of decisions) {
        const parsed = parseDecision(d);
        if (parsed) resolvedDecisions.set(parsed.key, parsed);
      }
      for (const { key, question, context, options } of resolvedDecisions.values()) {
        const ids = options.map((o) => o.id);
        const wording = JSON.stringify({ question, context, options });
        const existingDecision = this.sql(
          `SELECT decision_id, settled_option FROM decisions WHERE page_id = ? AND key = ?`,
          pageId,
          key,
        )[0];
        if (existingDecision) {
          const settled = existingDecision["settled_option"] === null ? null : str(existingDecision["settled_option"]);
          const nextSettled = settled !== null && ids.includes(settled) ? settled : null;
          this.sql(
            `UPDATE decisions SET question = ?, options = ?, settled_option = ?, wording = ? WHERE decision_id = ?`,
            question,
            JSON.stringify(ids),
            nextSettled,
            wording,
            existingDecision["decision_id"],
          );
        } else {
          this.sql(
            `INSERT INTO decisions (decision_id, page_id, key, question, options, wording) VALUES (?, ?, ?, ?, ?, ?)`,
            newId("dc", now),
            pageId,
            key,
            question,
            JSON.stringify(ids),
            wording,
          );
        }
      }
      const response = { pageId, projectId: str(projectId), version };
      const seq = this.emit("version", project, pageSlug, { version }, account, versionSealed, now);
      const withSeq = { ...response, seq };
      if (idem !== null) this.storeReceipt(account, "publish", idem, digest, receiptSealed, withSeq, now);
      return withSeq;
    });
    if ("gone" in out) return fail("NOT_FOUND");
    if ("aborted" in out) return fail("CONFLICT", { reason: "PUBLISH_ABORTED" });
    if ("reused" in out) return fail("CONFLICT", { reason: "RECEIPT_REUSED" });
    if ("conflict" in out) return fail("CONFLICT", { currentVersion: out.conflict });
    if ("replay" in out) return json({ ...(await this.openReceipt(account, "publish", idem ?? "", out.replay)), replayed: true });
    return json(out);
  }

  /** `null` when unseen, the stored (possibly sealed) response when replayed, `"reused"` for
   * another request. */
  private receipt(account: string, op: string, key: string, digest: string): StoredReceipt | "reused" | null {
    const row = this.sql(`SELECT digest, response, ids FROM receipts WHERE account = ? AND op = ? AND key = ?`, account, op, key)[0];
    if (!row) return null;
    if (str(row["digest"]) !== digest) return "reused";
    return { response: str(row["response"]), ids: str(row["ids"] ?? "{}") };
  }

  /** The receipt's response: its ids and counters plus the opened sealed part ({} once the
   * account's key was erased). */
  private async openReceipt(account: string, op: string, key: string, stored: StoredReceipt): Promise<Record<string, unknown>> {
    const opened = await this.openFor(account, `receipt:${op}:${key}`, stored.response);
    const ids = JSON.parse(stored.ids || "{}") as Record<string, unknown>;
    return { ...ids, ...(opened ? (JSON.parse(opened) as Record<string, unknown>) : {}) };
  }

  /** Seals the person's part of a receipt before the write's transaction (WebCrypto is
   * asynchronous), so the stored response is never plaintext, not even for a moment. */
  private sealReceipt(account: string, op: string, key: string, part: Record<string, unknown>): Promise<string> {
    return this.sealFor(account, `receipt:${op}:${key}`, JSON.stringify(part));
  }

  /** Stores a receipt: `sealed` from [`sealReceipt`], `ids` the ids and counters of the write. */
  private storeReceipt(account: string, op: string, key: string, digest: string, sealed: string, ids: Record<string, unknown>, now: number): void {
    this.sql(`INSERT INTO receipts (account, op, key, digest, response, ids, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)`, account, op, key, digest, sealed, JSON.stringify(ids), now);
  }

  /** Appends one change to the tenant feed and returns its sequence number. `data` holds ids
   * and counts only; the account and any text are in `sealed` (under the actor's key). */
  private emit(kind: "version" | "answer" | "comment", project: string, page: string, data: Record<string, unknown>, actor: string, sealed: string, now: number): number {
    this.sql(`INSERT INTO events (kind, project, page, data, created_at, actor, sealed) VALUES (?, ?, ?, ?, ?, ?, ?)`, kind, project, page, JSON.stringify(data), now, actor, sealed);
    return num(this.sql(`SELECT last_insert_rowid() AS seq`)[0]?.["seq"]);
  }

  private slugs(pageId: string): { project: string; page: string } {
    const r = this.sql(`SELECT j.slug AS project, p.slug AS page FROM pages p JOIN projects j ON j.project_id = p.project_id WHERE p.page_id = ?`, pageId)[0];
    return { project: str(r?.["project"]), page: str(r?.["page"]) };
  }

  private wordingOf(r: SqlRow, options: string[]): { context: string; labels: DecisionWording["options"] } {
    try {
      const w = JSON.parse(str(r["wording"])) as Partial<DecisionWording>;
      const labels = Array.isArray(w.options) ? w.options.filter((o) => options.includes(o.id)) : [];
      return { context: typeof w.context === "string" ? w.context : "", labels: labels.length ? labels : options.map((id) => ({ id, label: id, detail: "" })) };
    } catch {
      return { context: "", labels: options.map((id) => ({ id, label: id, detail: "" })) };
    }
  }

  private decisionsFor(pageId: string, account: string): Record<string, unknown>[] {
    return this.sql(`SELECT decision_id, key, question, options, answer_seq, settled_option, wording FROM decisions WHERE page_id = ? ORDER BY key`, pageId).map((r) => {
      const options = JSON.parse(str(r["options"])) as string[];
      const mine = this.sql(`SELECT option_id FROM answers WHERE decision_id = ? AND account = ? ORDER BY seq DESC LIMIT 1`, r["decision_id"], account)[0];
      const settled = r["settled_option"] === null ? null : str(r["settled_option"]);
      const vote = mine ? str(mine["option_id"]) : null;
      const { context, labels } = this.wordingOf(r, options);
      return {
        decisionId: str(r["decision_id"]),
        key: str(r["key"]),
        question: str(r["question"]),
        options,
        optionLabels: labels,
        context,
        answerSeq: num(r["answer_seq"]),
        settledOption: settled !== null && options.includes(settled) ? settled : null,
        myVote: vote !== null && options.includes(vote) ? vote : null,
      };
    });
  }

  /** Comments of a page with their bodies opened (erased accounts' comments are gone). */
  private async pageComments(pageId: string, limit: number): Promise<{ commentId: string; sectionId: string | null; author: string; body: string; at: number; untrusted: true }[]> {
    const rows = this.sql(`SELECT comment_id, section_id, account, body, created_at FROM comments WHERE page_id = ? ORDER BY created_at, comment_id LIMIT ?`, pageId, limit);
    const out = [];
    for (const c of rows) {
      const id = str(c["comment_id"]);
      out.push({ commentId: id, sectionId: c["section_id"] === null ? null : str(c["section_id"]), author: str(c["account"]), body: await this.openFor(str(c["account"]), `comment:${id}`, str(c["body"])), at: num(c["created_at"]), untrusted: true as const });
    }
    return out;
  }

  private async readPage(role: string | null, body: Record<string, unknown>): Promise<Response> {
    const p = this.page(body["project"], body["page"]);
    if (rank(role) < rank("viewer") || !p) return fail("NOT_FOUND");
    const files = this.sql(`SELECT path, mime, size FROM files WHERE page_id = ? AND version = ? ORDER BY path`, p.pageId, p.version);
    const comments = await this.pageComments(p.pageId, 10_000);
    return json({
      ...p,
      grantGeneration: this.grantGeneration,
      keyEpoch: Number(this.meta("key_epoch") ?? "1"),
      files: files.map((f) => ({ path: str(f["path"]), mime: str(f["mime"]), size: num(f["size"]) })),
      decisions: this.decisionsFor(p.pageId, String(body["account"])),
      comments: comments.map(({ at: _at, ...c }) => c),
    });
  }

  private async answer(role: string | null, account: string, body: Record<string, unknown>): Promise<Response> {
    const p = this.page(body["project"], body["page"]);
    if (rank(role) < rank("decider") || !p) return fail("NOT_FOUND");
    const decisionRef = body["decisionId"];
    const decisionKey = body["decisionKey"];
    const option = body["optionId"];
    const expectedSeq = body["expectedSeq"];
    const d = (typeof decisionKey === "string"
      ? this.sql(`SELECT decision_id, key, options, answer_seq FROM decisions WHERE key = ? AND page_id = ?`, decisionKey, p.pageId)
      : this.sql(`SELECT decision_id, key, options, answer_seq FROM decisions WHERE decision_id = ? AND page_id = ?`, decisionRef, p.pageId))[0];
    if (!d) return fail("NOT_FOUND");
    if (typeof option !== "string" || !(JSON.parse(str(d["options"])) as string[]).includes(option) || typeof expectedSeq !== "number") return fail("BAD_REQUEST");
    const notes = body["notes"] === undefined ? "" : body["notes"];
    if (typeof notes !== "string" || notes.length > 4000) return fail("BAD_REQUEST");
    const notesSecret = secretReason(notes);
    if (notesSecret) return fail("UNPROCESSABLE", { reason: notesSecret });
    const idem = body["idempotencyKey"] === undefined ? null : text(body["idempotencyKey"], 128);
    if (body["idempotencyKey"] !== undefined && !idem) return fail("BAD_REQUEST");
    const decisionId = str(d["decision_id"]);
    const key = str(d["key"]);
    // Hashed: the receipt binds the notes without keeping them.
    const digest = await sha256Hex(JSON.stringify(["answer", decisionId, option, expectedSeq, notes]));
    const surface = body["surface"] === "web" ? "web" : "api";
    const now = this.deps.now();
    const slugs = this.slugs(p.pageId);
    const answerId = newId("an", now);
    // Sealed before the transaction (WebCrypto is asynchronous): notes and the feed's account part.
    const sealedNotes = await this.sealFor(account, `notes:${answerId}`, notes);
    const sealedEvent = await this.sealFor(account, "event", JSON.stringify({ account, notes }));
    // What the person chose is sealed; the ids and counters are only known inside the transaction.
    const receiptSealed = idem === null ? "" : await this.sealReceipt(account, "answer", idem, { settledOption: option });
    const out = this.state.storage.transactionSync(() => {
      if (this.role(account) === null) return { gone: true as const };
      if (idem !== null) {
        const prior = this.receipt(account, "answer", idem, digest);
        if (prior === "reused") return { reused: true as const };
        if (prior !== null) return { replay: prior };
      }
      const seq = num(this.sql(`SELECT answer_seq FROM decisions WHERE decision_id = ?`, decisionId)[0]?.["answer_seq"]);
      if (seq !== expectedSeq) return { conflict: seq };
      this.sql(`INSERT INTO answers (answer_id, decision_id, account, option_id, seq, created_at, notes) VALUES (?, ?, ?, ?, ?, ?, ?)`, answerId, decisionId, account, option, seq + 1, now, sealedNotes);
      this.sql(`UPDATE decisions SET answer_seq = ?, settled_option = ? WHERE decision_id = ?`, seq + 1, option, decisionId);
      this.touch(p.pageId, now);
      const eventSeq = this.emit("answer", slugs.project, slugs.page, {
        decisionKey: key, optionId: option, answerSeq: seq + 1, surface, ...(idem === null ? {} : { idempotencyKey: idem }),
      }, account, sealedEvent, now);
      const response = { decisionId, settledOption: option, answerSeq: seq + 1, seq: eventSeq };
      if (idem !== null) this.storeReceipt(account, "answer", idem, digest, receiptSealed, { decisionId, answerSeq: seq + 1, seq: eventSeq }, now);
      return response;
    });
    if ("gone" in out) return fail("NOT_FOUND");
    if ("reused" in out) return fail("CONFLICT", { reason: "RECEIPT_REUSED" });
    if ("conflict" in out) return fail("CONFLICT", { answerSeq: out.conflict });
    if ("replay" in out) return json({ ...(await this.openReceipt(account, "answer", idem ?? "", out.replay)), replayed: true });
    return json(out);
  }

  private async comment(role: string | null, account: string, body: Record<string, unknown>): Promise<Response> {
    const p = this.page(body["project"], body["page"]);
    if (rank(role) < rank("commenter") || !p) return fail("NOT_FOUND");
    const text4k = text(body["body"], 4000);
    const section = body["sectionId"];
    if (!text4k || (section !== undefined && (typeof section !== "string" || !ID.test(section)))) return fail("BAD_REQUEST");
    const bodySecret = secretReason(text4k);
    if (bodySecret) return fail("UNPROCESSABLE", { reason: bodySecret });
    const clientId = body["clientId"] === undefined ? null : text(body["clientId"], 128);
    if (body["clientId"] !== undefined && !clientId) return fail("BAD_REQUEST");
    const now = this.deps.now();
    const slugs = this.slugs(p.pageId);
    const id = newId("cm", now);
    const sealedBody = await this.sealFor(account, `comment:${id}`, text4k);
    const sealedEvent = await this.sealFor(account, "event", JSON.stringify({ account, body: text4k }));
    const out = this.state.storage.transactionSync(() => {
      if (this.role(account) === null) return { gone: true as const };
      if (clientId !== null) {
        const prior = this.sql(`SELECT comment_id FROM comments WHERE account = ? AND client_id = ?`, account, clientId)[0];
        if (prior) return { commentId: str(prior["comment_id"]), replayed: true };
      }
      this.sql(`INSERT INTO comments (comment_id, page_id, section_id, account, body, created_at, client_id) VALUES (?, ?, ?, ?, ?, ?, ?)`, id, p.pageId, section ?? null, account, sealedBody, now, clientId);
      this.touch(p.pageId, now);
      const seq = this.emit("comment", slugs.project, slugs.page, {
        commentId: id, sectionId: section ?? null, ...(clientId === null ? {} : { clientId }),
      }, account, sealedEvent, now);
      return { commentId: id, seq };
    });
    if ("gone" in out) return fail("NOT_FOUND");
    return json(out);
  }

  /** Monotonic change feed after a cursor (viewer+). */
  private async events(role: string | null, body: Record<string, unknown>): Promise<Response> {
    if (rank(role) < rank("viewer")) return fail("NOT_FOUND");
    const after = body["after"] ?? 0;
    const limitRaw = body["limit"] ?? 100;
    if (typeof after !== "number" || !Number.isSafeInteger(after) || after < 0) return fail("BAD_REQUEST");
    if (typeof limitRaw !== "number" || !Number.isSafeInteger(limitRaw)) return fail("BAD_REQUEST");
    const limit = Math.max(1, Math.min(MAX_EVENTS_PAGE, limitRaw));
    const rows = this.sql(`SELECT seq, kind, project, page, data, created_at, actor, sealed FROM events WHERE seq > ? ORDER BY seq LIMIT ?`, after, limit + 1);
    const more = rows.length > limit;
    const events: { seq: number }[] = [];
    for (const r of rows.slice(0, limit)) events.push((await this.feedRow(r)) as { seq: number });
    const head = num(this.sql(`SELECT COALESCE(MAX(seq), 0) AS head FROM events`)[0]?.["head"]);
    return json({ events, next: events.length ? events[events.length - 1]!.seq : after, more, head });
  }

  /** Pages with their open decisions, for the web inbox (viewer+). */
  private inbox(role: string | null, account: string): Response {
    if (rank(role) < rank("viewer")) return fail("NOT_FOUND");
    const pages = this.sql(
      `SELECT p.page_id, p.slug AS page, j.slug AS project, p.current_version,
         (SELECT COUNT(*) FROM decisions d WHERE d.page_id = p.page_id) AS total,
         (SELECT COUNT(*) FROM decisions d WHERE d.page_id = p.page_id AND d.settled_option IS NULL) AS open,
         (SELECT COUNT(*) FROM comments c WHERE c.page_id = p.page_id) AS comments,
         (SELECT COALESCE(MAX(e.seq), 0) FROM events e WHERE e.project = j.slug AND e.page = p.slug) AS last_seq
       FROM pages p JOIN projects j ON j.project_id = p.project_id ORDER BY last_seq DESC, p.page_id LIMIT 200`,
    );
    return json({
      account,
      role,
      pages: pages.map((r) => ({
        project: str(r["project"]),
        page: str(r["page"]),
        version: num(r["current_version"]),
        decisions: num(r["total"]),
        open: num(r["open"]),
        comments: num(r["comments"]),
        questions: this.sql(`SELECT question FROM decisions WHERE page_id = ? AND settled_option IS NULL ORDER BY key LIMIT 3`, r["page_id"]).map((q) => str(q["question"])),
      })),
    });
  }

  /** Page read model for the web UI: decisions with labels, answer history and comment times. */
  /** Answers of a decision, newest first, with their notes opened. */
  private async answerHistory(decisionId: unknown, limit: number): Promise<{ account: string; optionId: string; seq: number; notes: string; at: number }[]> {
    const rows = this.sql(`SELECT answer_id, account, option_id, seq, notes, created_at FROM answers WHERE decision_id = ? ORDER BY seq DESC LIMIT ?`, decisionId, limit);
    const out = [];
    for (const a of rows) {
      out.push({ account: str(a["account"]), optionId: str(a["option_id"]), seq: num(a["seq"]), notes: await this.openFor(str(a["account"]), `notes:${str(a["answer_id"])}`, str(a["notes"])), at: num(a["created_at"]) });
    }
    return out;
  }

  private async webPage(role: string | null, account: string, body: Record<string, unknown>): Promise<Response> {
    const p = this.page(body["project"], body["page"]);
    if (rank(role) < rank("viewer") || !p) return fail("NOT_FOUND");
    const decisions = [];
    for (const d of this.decisionsFor(p.pageId, account)) decisions.push({ ...d, history: await this.answerHistory(d["decisionId"], 10) });
    const comments = await this.pageComments(p.pageId, 500);
    return json({
      ...p,
      // Signing inputs for the frame URL, read with the page (one tenant call, one snapshot).
      grantGeneration: this.grantGeneration,
      keyEpoch: Number(this.meta("key_epoch") ?? "1"),
      role,
      account,
      decisions,
      comments,
    });
  }

  /** Stores a one-time browser sign-in code (only its hash) for a member. */
  private handoffCreate(role: string | null, account: string, body: Record<string, unknown>): Response {
    if (rank(role) < rank("viewer")) return fail("NOT_FOUND");
    const codeHash = text(body["codeHash"], 64);
    const next = text(body["next"], 512);
    if (!codeHash || !/^[0-9a-f]{64}$/.test(codeHash) || !next) return fail("BAD_REQUEST");
    const now = this.deps.now();
    this.state.storage.transactionSync(() => {
      this.sql(`DELETE FROM handoffs WHERE expires_at < ?`, now);
      this.sql(`INSERT INTO handoffs (code_hash, account, next, expires_at) VALUES (?, ?, ?, ?)`, codeHash, account, next, now + HANDOFF_TTL_MS);
    });
    return json({ expiresAt: now + HANDOFF_TTL_MS });
  }

  /** Redeems a handoff code exactly once, while unexpired and the account is still a member. */
  private handoffRedeem(body: Record<string, unknown>): Response {
    const codeHash = text(body["codeHash"], 64);
    if (!codeHash) return fail("NOT_FOUND");
    const now = this.deps.now();
    const out = this.state.storage.transactionSync(() => {
      const row = this.sql(`SELECT account, next, expires_at, used FROM handoffs WHERE code_hash = ?`, codeHash)[0];
      if (!row || num(row["used"]) !== 0 || num(row["expires_at"]) <= now) return null;
      this.sql(`UPDATE handoffs SET used = 1 WHERE code_hash = ? AND used = 0`, codeHash);
      if (this.role(str(row["account"])) === null) return null;
      return { account: str(row["account"]), next: str(row["next"]) };
    });
    return out ? json(out) : fail("NOT_FOUND");
  }

  /**
   * First request of a verified Tamma seat: provisions the workspace on first use (the first
   * seat owns it), joins later seats of the same workspace at the default role unless an admin
   * removed them, and fences the DPoP proof id against replay.
   */
  private seatLogin(tenant: string, bound: string | null, body: Record<string, unknown>): Response {
    const account = text(body["account"], 64);
    const jti = body["jti"] === undefined ? null : text(body["jti"], 128);
    const jtiExpiresAt = body["jtiExpiresAt"];
    if (!account || !/^[a-z0-9_.-]{1,64}$/.test(account)) return fail("BAD_REQUEST");
    if (jti !== null && (typeof jtiExpiresAt !== "number" || !Number.isSafeInteger(jtiExpiresAt))) return fail("BAD_REQUEST");
    // `provision: false` (export, erasure): an unknown or erased workspace, or someone who is
    // not a member, gets 404 and nothing is written (not even the proof id).
    if (body["provision"] === false && (bound === null || this.role(account) === null)) return fail("NOT_FOUND");
    const now = this.deps.now();
    const out = this.state.storage.transactionSync(() => {
      if (jti !== null) {
        this.sql(`DELETE FROM dpop_jtis WHERE expires_at < ?`, now);
        if (this.sql(`SELECT 1 FROM dpop_jtis WHERE jti = ?`, jti)[0]) return { replay: true as const };
        this.sql(`INSERT INTO dpop_jtis (jti, expires_at) VALUES (?, ?)`, jti, jtiExpiresAt);
      }
      let provisioned = false;
      if (bound === null) {
        this.bind(tenant);
        this.sql(`INSERT INTO members (account, role) VALUES (?, 'owner')`, account);
        provisioned = true;
      } else if (this.role(account) === null) {
        if (this.sql(`SELECT 1 FROM removed_accounts WHERE account = ?`, account)[0]) return { removed: true as const };
        this.sql(`INSERT INTO members (account, role) VALUES (?, ?)`, account, SEAT_DEFAULT_ROLE);
      }
      return { role: this.role(account), provisioned };
    });
    if ("replay" in out) return fail("UNAUTHENTICATED");
    if ("removed" in out) return fail("NOT_FOUND");
    return json({ tenantId: tenant, account, role: out.role, provisioned: out.provisioned });
  }

  private liveAccess(role: string | null, body: Record<string, unknown>): Response {
    const project = this.sql(`SELECT project_id FROM projects WHERE slug = ?`, body["project"])[0];
    if (rank(role) < rank("viewer") || !project) return fail("NOT_FOUND");
    return json({ projectId: str(project["project_id"]), grantGeneration: this.grantGeneration });
  }

  /** Content Worker lookup by exact ids; never reveals whether an id exists elsewhere. */
  private contentAccess(body: Record<string, unknown>): Response {
    // Signed entry URLs use index.html. Resolve that path with the same case folding as
    // manifest validation while keeping other file lookups case-sensitive.
    const r = this.sql(
      `SELECT f.r2_key, f.mime FROM files f JOIN versions v ON v.page_id = f.page_id AND v.version = f.version
       JOIN pages p ON p.page_id = f.page_id
       WHERE p.project_id = ? AND f.page_id = ? AND f.version = ? AND v.state = 'active'
       AND (f.path = ? OR (? = 'index.html' AND f.path COLLATE NOCASE = 'index.html'))`,
      body["projectId"], body["pageId"], body["version"], body["file"], body["file"],
    )[0];
    if (!r) return fail("NOT_FOUND");
    return json({ r2Key: str(r["r2_key"]), mime: str(r["mime"]), grantGeneration: this.grantGeneration, keyEpoch: Number(this.meta("key_epoch") ?? "1") });
  }

  private parseBlobKeys(tenant: string, raw: unknown): string[] | null {
    if (!Array.isArray(raw)) return null;
    const valid: string[] = [];
    const seen = new Set<string>();
    for (const k of raw) {
      if (typeof k !== "string" || !isTenantBlobKey(tenant, k)) return null;
      if (!seen.has(k)) {
        seen.add(k);
        valid.push(k);
      }
    }
    return valid;
  }

  private committedKeySet(keys: readonly string[]): Set<string> {
    const committed = new Set<string>();
    const CHUNK = 50;
    for (let i = 0; i < keys.length; i += CHUNK) {
      const slice = keys.slice(i, i + CHUNK);
      const placeholders = slice.map(() => "?").join(", ");
      const rows = this.sql(`SELECT DISTINCT r2_key FROM files WHERE r2_key IN (${placeholders})`, ...slice);
      for (const row of rows) committed.add(str(row["r2_key"]));
    }
    return committed;
  }

  private deletePendingBlobRows(keys: readonly string[]): void {
    const CHUNK = 50;
    for (let i = 0; i < keys.length; i += CHUNK) {
      const slice = keys.slice(i, i + CHUNK);
      const placeholders = slice.map(() => "?").join(", ");
      this.sql(`DELETE FROM pending_blob_deletes WHERE r2_key IN (${placeholders})`, ...slice);
    }
  }

  private fencePublishId(publishId: string, now: number): void {
    this.sql(
      `INSERT INTO aborted_publishes (publish_id, aborted_at) VALUES (?, ?)
       ON CONFLICT(publish_id) DO UPDATE SET aborted_at = excluded.aborted_at`,
      publishId,
      now,
    );
    const cutoff = now - ABORTED_PUBLISH_TTL_MS;
    this.sql(`DELETE FROM aborted_publishes WHERE aborted_at < ? AND publish_id != ?`, cutoff, publishId);
    const count = num(this.sql(`SELECT COUNT(*) AS n FROM aborted_publishes`)[0]?.["n"]);
    if (count > MAX_ABORTED_PUBLISHES) {
      this.sql(
        `DELETE FROM aborted_publishes
         WHERE publish_id != ?
           AND publish_id NOT IN (
             SELECT publish_id FROM aborted_publishes ORDER BY aborted_at DESC, rowid DESC LIMIT ?
           )`,
        publishId,
        MAX_ABORTED_PUBLISHES,
      );
    }
  }

  private markPublishAborted(publishId: string, now: number): void {
    this.fencePublishId(publishId, now);
    this.sql(`UPDATE pending_blob_deletes SET eligible_at = 0 WHERE publish_id = ?`, publishId);
  }

  private hasEligiblePendingBlobDeletes(now: number): boolean {
    return (
      this.sql(
        `SELECT 1 FROM pending_blob_deletes p
         WHERE p.eligible_at <= ?
           AND NOT EXISTS (SELECT 1 FROM files f WHERE f.r2_key = p.r2_key)
         LIMIT 1`,
        now,
      ).length > 0
    );
  }

  private pendingBlobDeleteItems(
    limit: number,
    now: number,
    cursor: { attempts: number; r2Key: string } | null,
  ): { key: string; attempts: number }[] {
    const capped = Math.max(1, Math.min(500, Math.floor(limit)));
    return this.state.storage.transactionSync(() => {
      // Remove any stale pending rows whose blobs are already committed in `files`.
      this.sql(
        `DELETE FROM pending_blob_deletes
         WHERE EXISTS (SELECT 1 FROM files f WHERE f.r2_key = pending_blob_deletes.r2_key)`,
      );
      const selected =
        cursor === null
          ? this.sql(
              `SELECT p.r2_key, p.publish_id, p.attempts
               FROM pending_blob_deletes p
               WHERE p.eligible_at <= ?
               ORDER BY p.attempts ASC, p.r2_key ASC
               LIMIT ?`,
              now,
              capped,
            )
          : this.sql(
              `SELECT p.r2_key, p.publish_id, p.attempts
               FROM pending_blob_deletes p
               WHERE p.eligible_at <= ?
                 AND (p.attempts > ? OR (p.attempts = ? AND p.r2_key > ?))
               ORDER BY p.attempts ASC, p.r2_key ASC
               LIMIT ?`,
              now,
              cursor.attempts,
              cursor.attempts,
              cursor.r2Key,
              capped,
            );
      const fenced = new Set<string>();
      for (const row of selected) {
        const pid = row["publish_id"];
        if (typeof pid === "string" && pid.length > 0 && !fenced.has(pid)) {
          fenced.add(pid);
          this.fencePublishId(pid, now);
        }
      }
      return selected.map((r) => ({ key: str(r["r2_key"]), attempts: num(r["attempts"]) }));
    });
  }

  private abortPublish(tenant: string, body: Record<string, unknown>): Response {
    const publishId = text(body["publishId"], 64);
    if (!publishId || !ID.test(publishId)) return fail("BAD_REQUEST");
    const valid = this.parseBlobKeys(tenant, body["keys"]);
    if (!valid) return fail("BAD_REQUEST");
    const now = this.deps.now();
    const keys = this.state.storage.transactionSync(() => {
      const preRegistered = this.sql(`SELECT r2_key FROM pending_blob_deletes WHERE publish_id = ?`, publishId).map((r) => str(r["r2_key"]));
      const allKeys = [...new Set([...valid, ...preRegistered])];
      const committed = this.committedKeySet(allKeys);
      // If any key from this publish already committed in `files`, the publish succeeded;
      // never fence or return keys for deletion.
      if (committed.size > 0) {
        const stale = preRegistered.filter((k) => committed.has(k));
        if (stale.length > 0) this.deletePendingBlobRows(stale);
        return [];
      }
      this.markPublishAborted(publishId, now);
      const uncommitted = valid.filter((k) => !committed.has(k));
      for (const k of uncommitted) {
        this.sql(
          `INSERT INTO pending_blob_deletes (r2_key, created_at, publish_id, eligible_at, attempts, last_attempt_at)
           VALUES (?, ?, ?, 0, 0, 0)
           ON CONFLICT(r2_key) DO UPDATE SET eligible_at = CASE
             WHEN pending_blob_deletes.publish_id IS NULL OR pending_blob_deletes.publish_id = excluded.publish_id THEN 0
             ELSE pending_blob_deletes.eligible_at
           END`,
          k,
          now,
          publishId,
        );
      }
      return uncommitted;
    });
    return json({ keys });
  }

  private enqueueBlobDeletes(tenant: string, body: Record<string, unknown>): Response {
    const valid = this.parseBlobKeys(tenant, body["keys"]);
    if (!valid) return fail("BAD_REQUEST");
    if (valid.length === 0) return json({ enqueued: 0 });
    const now = this.deps.now();
    const enqueued = this.state.storage.transactionSync(() => {
      const committed = this.committedKeySet(valid);
      let count = 0;
      for (const k of valid) {
        if (committed.has(k)) continue;
        const existing = this.sql(`SELECT publish_id FROM pending_blob_deletes WHERE r2_key = ?`, k)[0];
        if (existing && typeof existing["publish_id"] === "string" && existing["publish_id"].length > 0) {
          this.fencePublishId(str(existing["publish_id"]), now);
        }
        this.sql(
          `INSERT INTO pending_blob_deletes (r2_key, created_at, publish_id, eligible_at, attempts, last_attempt_at)
           VALUES (?, ?, NULL, 0, 0, 0)
           ON CONFLICT(r2_key) DO UPDATE SET eligible_at = 0`,
          k,
          now,
        );
        count += 1;
      }
      return count;
    });
    return json({ enqueued });
  }

  private pendingBlobDeletes(tenant: string, body: Record<string, unknown>): Response {
    const rawLimit = body["limit"];
    const limit = typeof rawLimit === "number" && Number.isFinite(rawLimit) ? rawLimit : 100;
    let cursor: { attempts: number; r2Key: string } | null = null;
    if (body["afterKey"] !== undefined) {
      const afterKey = body["afterKey"];
      const afterAttempts = body["afterAttempts"] ?? 0;
      if (
        typeof afterKey !== "string" ||
        !isTenantBlobKey(tenant, afterKey) ||
        typeof afterAttempts !== "number" ||
        !Number.isInteger(afterAttempts) ||
        afterAttempts < 0
      ) {
        return fail("BAD_REQUEST");
      }
      cursor = { attempts: afterAttempts, r2Key: afterKey };
    }
    const items = this.pendingBlobDeleteItems(limit, this.deps.now(), cursor);
    return json({ keys: items.map((item) => item.key), items });
  }

  private ackBlobDeletes(tenant: string, body: Record<string, unknown>): Response {
    const valid = this.parseBlobKeys(tenant, body["keys"]);
    if (!valid) return fail("BAD_REQUEST");
    if (valid.length === 0) return json({ deleted: 0 });
    this.state.storage.transactionSync(() => {
      this.deletePendingBlobRows(valid);
    });
    return json({ deleted: valid.length });
  }

  private nackBlobDeletes(tenant: string, body: Record<string, unknown>): Response {
    const valid = this.parseBlobKeys(tenant, body["keys"]);
    if (!valid) return fail("BAD_REQUEST");
    if (valid.length === 0) return json({ updated: 0 });
    const now = this.deps.now();
    this.state.storage.transactionSync(() => {
      const CHUNK = 50;
      for (let i = 0; i < valid.length; i += CHUNK) {
        const slice = valid.slice(i, i + CHUNK);
        const placeholders = slice.map(() => "?").join(", ");
        this.sql(
          `UPDATE pending_blob_deletes
           SET attempts = attempts + 1, last_attempt_at = ?
           WHERE r2_key IN (${placeholders})`,
          now,
          ...slice,
        );
      }
    });
    return json({ updated: valid.length });
  }
}
