/**
 * Per-tenant SQLite Durable Object (`idFromName(tenantId)`). It is the hosted catalog for
 * one workspace: members, projects, pages, versions, decisions (append-only answers with
 * compare-and-set), comments and the grant generation that fences signed links and live
 * sockets. It is reachable only through internal calls from the app / content Workers and
 * binds itself to the first tenant id it serves; a mismatching tenant header is a 404.
 */

import { fail, json, readJson } from "./http.js";
import { ID, newId } from "./ids.js";
import { isTenantBlobKey } from "./r2-paths.js";
import type { DurableObjectStateLike, LawhEnv, SqlRow, SqlValue } from "./runtime.js";

export const INTERNAL_TENANT = "x-lawh-internal-tenant";

export const ROLES = ["viewer", "commenter", "decider", "manager", "admin", "owner"] as const;
export type Role = (typeof ROLES)[number];

function rank(role: string | null): number {
  return role === null ? -1 : ROLES.indexOf(role as Role);
}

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
];

export interface TenantDeps {
  readonly now: () => number;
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
    _env: LawhEnv,
    deps: Partial<TenantDeps> = {},
  ) {
    this.deps = { now: deps.now ?? (() => Date.now()) };
    for (const s of SCHEMA) this.sql(s);
    this.migratePendingBlobDeletes();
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
    if (op === "provision") {
      if (bound !== null) return fail("CONFLICT");
      const owner = text(body["owner"], 64);
      if (!owner) return fail("BAD_REQUEST");
      this.state.storage.transactionSync(() => {
        this.setMeta("tenant_id", tenant);
        this.setMeta("grant_generation", "1");
        this.setMeta("key_epoch", "1");
        this.sql(`INSERT INTO members (account, role) VALUES (?, 'owner')`, owner);
      });
      return json({ tenantId: tenant, grantGeneration: 1 });
    }
    if (bound === null) return fail("NOT_FOUND");
    const account = body["account"];
    const role = this.role(account);
    switch (op) {
      case "member_set":
        return this.memberSet(role, body);
      case "can_publish":
        return this.canPublish(tenant, role, body);
      case "publish":
        return this.publish(role, body);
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
        return this.readPage(role, body);
      case "answer":
        return this.answer(role, String(account), body);
      case "comment":
        return this.comment(role, String(account), body);
      case "live_access":
        return this.liveAccess(role, body);
      case "content_access":
        return this.contentAccess(body);
      default:
        return fail("BAD_REQUEST");
    }
  }

  private memberSet(role: string | null, body: Record<string, unknown>): Response {
    const target = text(body["target"], 64);
    const newRole = body["role"];
    if (rank(role) < rank("admin")) return fail("NOT_FOUND");
    if (!target || (newRole !== null && rank(String(newRole)) < 0)) return fail("BAD_REQUEST");
    const generation = this.state.storage.transactionSync(() => {
      if (newRole === null) this.sql(`DELETE FROM members WHERE account = ?`, target);
      else this.sql(`INSERT INTO members (account, role) VALUES (?, ?) ON CONFLICT(account) DO UPDATE SET role = excluded.role`, target, newRole);
      const g = this.grantGeneration + 1;
      this.setMeta("grant_generation", String(g));
      return g;
    });
    const projects = this.sql(`SELECT project_id FROM projects ORDER BY project_id`).map((r) => str(r["project_id"]));
    return json({ grantGeneration: generation, projectIds: projects });
  }

  private canPublish(tenant: string, role: string | null, body: Record<string, unknown>): Response {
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

  private publish(role: string | null, body: Record<string, unknown>): Response {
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
    const expected = body["expectedBaseVersion"];
    const out = this.state.storage.transactionSync(() => {
      if (publishId !== null) {
        const aborted = this.sql(`SELECT 1 FROM aborted_publishes WHERE publish_id = ?`, publishId)[0];
        if (aborted) return { aborted: true as const };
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
      if (existing) this.sql(`UPDATE pages SET current_version = ? WHERE page_id = ?`, version, pageId);
      else this.sql(`INSERT INTO pages (page_id, project_id, slug, current_version) VALUES (?, ?, ?, 1)`, pageId, projectId, pageSlug);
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
      const resolvedDecisions = new Map<string, { key: string; question: string; options: string[] }>();
      for (const d of decisions) {
        if (typeof d !== "object" || d === null) continue;
        const spec = d as Record<string, unknown>;
        const key = text(spec["key"], 64);
        const question = text(spec["question"], 500);
        const options = Array.isArray(spec["options"]) ? spec["options"].filter((o): o is string => typeof o === "string" && ID.test(o)) : [];
        if (!key || !question || options.length === 0) continue;
        resolvedDecisions.set(key, { key, question, options });
      }
      for (const { key, question, options } of resolvedDecisions.values()) {
        const existingDecision = this.sql(
          `SELECT decision_id, settled_option FROM decisions WHERE page_id = ? AND key = ?`,
          pageId,
          key,
        )[0];
        if (existingDecision) {
          const settled = existingDecision["settled_option"] === null ? null : str(existingDecision["settled_option"]);
          const nextSettled = settled !== null && options.includes(settled) ? settled : null;
          this.sql(
            `UPDATE decisions SET question = ?, options = ?, settled_option = ? WHERE decision_id = ?`,
            question,
            JSON.stringify(options),
            nextSettled,
            existingDecision["decision_id"],
          );
        } else {
          this.sql(
            `INSERT INTO decisions (decision_id, page_id, key, question, options) VALUES (?, ?, ?, ?, ?)`,
            newId("dc", now),
            pageId,
            key,
            question,
            JSON.stringify(options),
          );
        }
      }
      return { pageId, projectId: str(projectId), version };
    });
    if ("aborted" in out) return fail("CONFLICT", { reason: "PUBLISH_ABORTED" });
    if ("conflict" in out) return fail("CONFLICT", { currentVersion: out.conflict });
    return json(out);
  }

  private decisionsFor(pageId: string, account: string): unknown[] {
    return this.sql(`SELECT decision_id, key, question, options, answer_seq, settled_option FROM decisions WHERE page_id = ? ORDER BY key`, pageId).map((r) => {
      const options = JSON.parse(str(r["options"])) as string[];
      const mine = this.sql(`SELECT option_id FROM answers WHERE decision_id = ? AND account = ? ORDER BY seq DESC LIMIT 1`, r["decision_id"], account)[0];
      const settled = r["settled_option"] === null ? null : str(r["settled_option"]);
      const vote = mine ? str(mine["option_id"]) : null;
      return {
        decisionId: str(r["decision_id"]),
        key: str(r["key"]),
        question: str(r["question"]),
        options,
        answerSeq: num(r["answer_seq"]),
        settledOption: settled !== null && options.includes(settled) ? settled : null,
        myVote: vote !== null && options.includes(vote) ? vote : null,
      };
    });
  }

  private readPage(role: string | null, body: Record<string, unknown>): Response {
    const p = this.page(body["project"], body["page"]);
    if (rank(role) < rank("viewer") || !p) return fail("NOT_FOUND");
    const files = this.sql(`SELECT path, mime, size FROM files WHERE page_id = ? AND version = ? ORDER BY path`, p.pageId, p.version);
    const comments = this.sql(`SELECT comment_id, section_id, account, body FROM comments WHERE page_id = ? ORDER BY created_at, comment_id`, p.pageId);
    return json({
      ...p,
      grantGeneration: this.grantGeneration,
      keyEpoch: Number(this.meta("key_epoch") ?? "1"),
      files: files.map((f) => ({ path: str(f["path"]), mime: str(f["mime"]), size: num(f["size"]) })),
      decisions: this.decisionsFor(p.pageId, String(body["account"])),
      comments: comments.map((c) => ({ commentId: str(c["comment_id"]), sectionId: c["section_id"] === null ? null : str(c["section_id"]), author: str(c["account"]), body: str(c["body"]), untrusted: true })),
    });
  }

  private answer(role: string | null, account: string, body: Record<string, unknown>): Response {
    const p = this.page(body["project"], body["page"]);
    if (rank(role) < rank("decider") || !p) return fail("NOT_FOUND");
    const decisionId = body["decisionId"];
    const option = body["optionId"];
    const expectedSeq = body["expectedSeq"];
    const d = this.sql(`SELECT options, answer_seq FROM decisions WHERE decision_id = ? AND page_id = ?`, decisionId, p.pageId)[0];
    if (!d) return fail("NOT_FOUND");
    if (typeof option !== "string" || !(JSON.parse(str(d["options"])) as string[]).includes(option) || typeof expectedSeq !== "number") return fail("BAD_REQUEST");
    const now = this.deps.now();
    const out = this.state.storage.transactionSync(() => {
      const seq = num(this.sql(`SELECT answer_seq FROM decisions WHERE decision_id = ?`, decisionId)[0]?.["answer_seq"]);
      if (seq !== expectedSeq) return { conflict: seq };
      this.sql(`INSERT INTO answers (answer_id, decision_id, account, option_id, seq, created_at) VALUES (?, ?, ?, ?, ?, ?)`, newId("an", now), decisionId, account, option, seq + 1, now);
      this.sql(`UPDATE decisions SET answer_seq = ?, settled_option = ? WHERE decision_id = ?`, seq + 1, option, decisionId);
      return { answerSeq: seq + 1 };
    });
    if ("conflict" in out) return fail("CONFLICT", { answerSeq: out.conflict });
    return json({ decisionId, settledOption: option, answerSeq: out.answerSeq });
  }

  private comment(role: string | null, account: string, body: Record<string, unknown>): Response {
    const p = this.page(body["project"], body["page"]);
    if (rank(role) < rank("commenter") || !p) return fail("NOT_FOUND");
    const text4k = text(body["body"], 4000);
    const section = body["sectionId"];
    if (!text4k || (section !== undefined && (typeof section !== "string" || !ID.test(section)))) return fail("BAD_REQUEST");
    const id = newId("cm", this.deps.now());
    this.sql(`INSERT INTO comments (comment_id, page_id, section_id, account, body, created_at) VALUES (?, ?, ?, ?, ?, ?)`, id, p.pageId, section ?? null, account, text4k, this.deps.now());
    return json({ commentId: id });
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
