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
  `CREATE TABLE IF NOT EXISTS pending_blob_deletes (r2_key TEXT PRIMARY KEY, created_at INTEGER NOT NULL)`,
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
        return rank(role) >= rank("manager") ? json({ ok: true, pendingBlobDeletes: this.pendingBlobDeleteKeys(100) }) : fail("NOT_FOUND");
      case "publish":
        return this.publish(role, body);
      case "uncommitted_keys":
        return this.uncommittedKeys(tenant, body);
      case "enqueue_blob_deletes":
        return this.enqueueBlobDeletes(tenant, body);
      case "pending_blob_deletes":
        return this.pendingBlobDeletes(body);
      case "ack_blob_deletes":
        return this.ackBlobDeletes(tenant, body);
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

  private publish(role: string | null, body: Record<string, unknown>): Response {
    if (rank(role) < rank("manager")) return fail("NOT_FOUND");
    const project = text(body["project"], 64);
    const pageSlug = text(body["page"], 64);
    const files = body["files"];
    const decisions = Array.isArray(body["decisions"]) ? (body["decisions"] as unknown[]) : [];
    if (!project || !pageSlug || !ID.test(project) || !ID.test(pageSlug) || !Array.isArray(files)) return fail("BAD_REQUEST");
    const expected = body["expectedBaseVersion"];
    const now = this.deps.now();
    const out = this.state.storage.transactionSync(() => {
      let projectId = this.sql(`SELECT project_id FROM projects WHERE slug = ?`, project)[0]?.["project_id"];
      if (projectId === undefined) {
        projectId = newId("pj", now);
        this.sql(`INSERT INTO projects (project_id, slug) VALUES (?, ?)`, projectId, project);
      }
      const existing = this.page(project, pageSlug);
      const current = existing?.version ?? 0;
      if (typeof expected === "number" && expected !== current) return { conflict: current };
      const pageId = existing?.pageId ?? newId("pg", now);
      const version = current + 1;
      if (existing) this.sql(`UPDATE pages SET current_version = ? WHERE page_id = ?`, version, pageId);
      else this.sql(`INSERT INTO pages (page_id, project_id, slug, current_version) VALUES (?, ?, ?, 1)`, pageId, projectId, pageSlug);
      this.sql(`INSERT INTO versions (page_id, version, state) VALUES (?, ?, 'active')`, pageId, version);
      for (const f of files as Record<string, unknown>[]) {
        this.sql(`INSERT INTO files (page_id, version, path, r2_key, mime, size, sha256) VALUES (?, ?, ?, ?, ?, ?, ?)`,
          pageId, version, f["path"], f["r2Key"], f["mime"], f["size"], f["sha256"]);
      }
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

  private pendingBlobDeleteKeys(limit: number): string[] {
    const capped = Math.max(1, Math.min(500, Math.floor(limit)));
    return this.sql(
      `SELECT p.r2_key FROM pending_blob_deletes p
       WHERE NOT EXISTS (SELECT 1 FROM files f WHERE f.r2_key = p.r2_key)
       ORDER BY p.created_at, p.r2_key
       LIMIT ?`,
      capped,
    ).map((r) => str(r["r2_key"]));
  }

  private uncommittedKeys(tenant: string, body: Record<string, unknown>): Response {
    const valid = this.parseBlobKeys(tenant, body["keys"]);
    if (!valid) return fail("BAD_REQUEST");
    if (valid.length === 0) return json({ keys: [] });
    const committed = this.committedKeySet(valid);
    return json({ keys: valid.filter((k) => !committed.has(k)) });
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
        this.sql(`INSERT OR IGNORE INTO pending_blob_deletes (r2_key, created_at) VALUES (?, ?)`, k, now);
        count += 1;
      }
      return count;
    });
    return json({ enqueued });
  }

  private pendingBlobDeletes(body: Record<string, unknown>): Response {
    const rawLimit = body["limit"];
    const limit = typeof rawLimit === "number" && Number.isFinite(rawLimit) ? rawLimit : 100;
    return json({ keys: this.pendingBlobDeleteKeys(limit) });
  }

  private ackBlobDeletes(tenant: string, body: Record<string, unknown>): Response {
    const valid = this.parseBlobKeys(tenant, body["keys"]);
    if (!valid) return fail("BAD_REQUEST");
    if (valid.length === 0) return json({ deleted: 0 });
    this.state.storage.transactionSync(() => {
      const CHUNK = 50;
      for (let i = 0; i < valid.length; i += CHUNK) {
        const slice = valid.slice(i, i + CHUNK);
        const placeholders = slice.map(() => "?").join(", ");
        this.sql(`DELETE FROM pending_blob_deletes WHERE r2_key IN (${placeholders})`, ...slice);
      }
    });
    return json({ deleted: valid.length });
  }
}
