/**
 * Demo daemon for the D6-3 document lineage and D8-6 connector ops. Every
 * response uses tammad's exact wire shapes (`document.lineage`,
 * `connector.account.*`, `stack.*`, `tracker.linear.doc.*`,
 * `lawh.publish_document`) so the normalizers in `lib/connectors` and
 * `lib/lineage` run identically against demo and live data. Governed writes
 * fail with `GOVERNANCE.CONFIRMATION_REQUIRED` until explicitly confirmed,
 * exactly like tammad at dial 75.
 */
import { DOCUMENT_TYPES } from "@tamma/document-contracts";
import type { DaemonOp } from "../../lib/ipc/daemon-ops";
import { TransportError } from "../../lib/ipc/transport";

type Op<K extends DaemonOp["op"]> = Extract<DaemonOp, { op: K }>;

const MIN = 60_000;
const ISSUE = "TAM-32";
const WORKFLOW = "wf-d8-6";

interface DemoDoc {
  id: string;
  type: string;
  lineage: string;
  revision: number;
  parentRevision?: number;
  inputs: string[];
  state: "draft" | "validated" | "reviewed" | "accepted" | "rejected" | "escalated";
  title: string;
  digest: string;
  minutesAgo: number;
}

/** Deterministic hex digest for demo documents (not a real hash; never used for trust). */
function demoDigest(seed: string): string {
  let h = 0x811c9dc5;
  let out = "";
  for (let round = 0; round < 8; round++) {
    for (let i = 0; i < seed.length; i++) h = Math.imul(h ^ seed.charCodeAt(i), 0x01000193) >>> 0;
    h = Math.imul(h ^ round, 0x01000193) >>> 0;
    out += h.toString(16).padStart(8, "0");
  }
  return out;
}

/** One issue-anchored chain covering all 17 typed document kinds. */
function seedDocuments(): DemoDoc[] {
  const docs: DemoDoc[] = [];
  let prev: string | null = null;
  DOCUMENT_TYPES.forEach((t, i) => {
    const id = `doc-${t.wire}`;
    docs.push({
      id,
      type: t.wire,
      lineage: `lin-${t.wire}`,
      revision: 1,
      inputs: prev ? [prev] : [],
      state: i < 12 ? "accepted" : i < 15 ? "reviewed" : "validated",
      title: `${t.name} for ${ISSUE}`,
      digest: demoDigest(`${id}:1`),
      minutesAgo: 400 - i * 20,
    });
    prev = id;
  });
  // The Plan was revised twice (revise-with-notes loop): rev 2 and rev 3 share its lineage.
  const plan = docs.find((d) => d.type === "plan");
  if (plan) {
    plan.state = "reviewed";
    docs.push({ ...plan, id: "doc-plan-r2", revision: 2, parentRevision: 1, state: "rejected", digest: demoDigest("doc-plan:2"), minutesAgo: plan.minutesAgo - 5 });
    docs.push({ ...plan, id: "doc-plan-r3", revision: 3, parentRevision: 2, state: "accepted", digest: demoDigest("doc-plan:3"), minutesAgo: plan.minutesAgo - 9 });
  }
  return docs;
}

export class DemoConnectors {
  private readonly docs = seedDocuments();
  private stackStatus: "interrupted" | "merged" = "interrupted";
  private publications = new Map<string, { id: string; revision: number }>();
  private lawhVersions = new Map<string, number>();
  private syncedAt: Record<string, number>;
  private extraAccounts: Record<string, unknown>[] = [];
  private removedAccounts = new Set<string>();

  constructor(private readonly now: () => number) {
    this.syncedAt = { linear: now() - 4 * MIN, "github_project:PVT_roadmap": now() - 12 * MIN, "jira:TAM": now() - 95 * MIN };
  }

  private iso(minutesAgo: number): string {
    return new Date(this.now() - minutesAgo * MIN).toISOString();
  }

  private stored(d: DemoDoc, ord: number): Record<string, unknown> {
    return {
      envelope: {
        envelopeVersion: 1,
        documentId: d.id,
        documentType: d.type,
        lineageId: d.lineage,
        revision: d.revision,
        ...(d.parentRevision ? { parentRevision: d.parentRevision } : {}),
        schemaVersion: 1,
        workflowId: WORKFLOW,
        issueId: ISSUE,
        producer: { role: d.type === "review" ? "reviewer" : "architect", action: `produce_${d.type.replace(/-/g, "_")}` },
        inputIds: d.inputs,
        contentDigest: `sha256:${d.digest}`,
        createdAt: this.iso(d.minutesAgo),
        body: { title: d.title, summary: `Demo ${d.type} body (token=REDACTED-BY-DAEMON)` },
      },
      issue_id: ISSUE,
      state: d.state,
      correlation_id: `corr-${WORKFLOW}`,
      ord,
      updated_at: this.iso(d.minutesAgo - 1),
    };
  }

  private all(): Record<string, unknown>[] {
    return this.docs.map((d, i) => this.stored(d, i + 1));
  }

  handle(op: DaemonOp): unknown {
    switch (op.op) {
      case "document_list":
        return this.documentList(op);
      case "document_lineage":
        return this.lineage(op);
      case "connector_account_list":
        return { accounts: this.accounts().filter((a) => !op.kind || a["kind"] === op.kind), bindings: [{ scope_kind: "project", scope_id: "tamma-desktop", purpose: "forge", account_id: "gh-work", generation: 3 }] };
      case "connector_account_bind":
        return this.accountBind(op);
      case "connector_account_remove":
        this.removedAccounts.add(op.account_id);
        this.extraAccounts = this.extraAccounts.filter((a) => a["account_id"] !== op.account_id);
        return { removed: true, account_id: op.account_id, quarantined_mutations: 0 };
      case "connector_account_resources":
        return this.accountResources(op);
      case "connector_account_status":
        return this.accountStatus(op);
      case "connector_sync_run":
        this.syncedAt[op.resource] = this.now();
        return { resource: op.resource, partial: false, synced: 12, observed_at: new Date(this.now()).toISOString() };
      case "stack_list":
        return { stacks: [this.stack()] };
      case "stack_merge":
        return this.stackMerge(op);
      case "linear_doc_publish":
        return this.linearPublish(op);
      case "linear_doc_reconcile":
        return { publication_id: op.publication_id, proposals: [] };
      case "lawh_publish_document":
        return this.lawhPublish(op);
      default:
        throw new TransportError("DAEMON.RPC_ERROR", `unsupported demo op ${op.op}`);
    }
  }

  private documentList(op: Op<"document_list">): unknown {
    const docs = this.all().filter((d) => {
      const env = d["envelope"] as Record<string, unknown>;
      return (!op.document_type || env["documentType"] === op.document_type) && (!op.issue_id || d["issue_id"] === op.issue_id);
    });
    return { documents: docs.slice(0, op.limit ?? 50), has_more: false, next_after: docs.length };
  }

  private lineage(op: Op<"document_lineage">): unknown {
    const all = this.all();
    if (op.issue_id) return { issue_id: op.issue_id, documents: op.issue_id === ISSUE ? all : [], has_more: false };
    const i = this.docs.findIndex((d) => d.id === op.document_id);
    const doc = this.docs[i];
    if (!doc) throw new TransportError("DAEMON.RPC_ERROR", `unknown document \`${op.document_id ?? ""}\``);
    const pick = (pred: (d: DemoDoc) => boolean) => this.docs.flatMap((d, j) => (pred(d) ? [all[j]] : []));
    return {
      document: all[i],
      issue_id: ISSUE,
      workflow_id: WORKFLOW,
      correlation_id: `corr-${WORKFLOW}`,
      revisions: pick((d) => d.lineage === doc.lineage),
      parents: pick((d) => doc.inputs.includes(d.id)),
      children: pick((d) => d.inputs.includes(doc.id)),
      reviews: doc.type === "review" ? [] : pick((d) => d.type === "review"),
      transitions: [
        { from: null, to: "draft", reason: "produced", at: this.iso(doc.minutesAgo) },
        { from: "draft", to: "validated", reason: "schema ok", at: this.iso(doc.minutesAgo - 1) },
        ...(doc.state === "accepted" || doc.state === "reviewed" ? [{ from: "validated", to: "reviewed", reason: "review verdict", at: this.iso(doc.minutesAgo - 2) }] : []),
        ...(doc.state === "accepted" ? [{ from: "reviewed", to: "accepted", reason: "dial 75 auto-accept", at: this.iso(doc.minutesAgo - 3) }] : []),
      ],
    };
  }

  private accounts(): Record<string, unknown>[] {
    const acct = (account_id: string, kind: string, host: string, login: string, auth_status: string, writable = true) => ({
      account_id,
      kind,
      host,
      api_base: `https://api.${host}`,
      principal: { id: `${account_id}-principal`, login },
      installation: null,
      username: null,
      label: null,
      credential_kind: "token",
      scopes: kind === "linear" ? ["read", "write"] : ["repo", "project"],
      vault: { backend: "keychain", generation: 1 },
      generation: 3,
      auth_status,
      status: "active",
      capabilities: { observed_at: this.iso(3), operations: { read: { readable: true, writable: false, reason: null }, write: { readable: true, writable, reason: writable ? null : "token lacks write scope" } } },
      created_at: this.iso(60 * 24 * 9),
      updated_at: this.iso(3),
    });
    const defaults = [
      acct("gh-work", "github", "github.com", "tamma-bot", "ok"),
      acct("gh-oss", "github", "github.com", "tamma-oss", "ok"),
      acct("gitlab-acme", "gitlab", "gitlab.com", "acme-ci", "expired"),
      acct("gitea-home", "gitea", "git.home.invalid", "builder", "ok", false),
      acct("linear", "linear", "linear.app", "tamma", "ok"),
      acct("jira", "jira", "acme.atlassian.net", "grace", "ok"),
      acct("gh-projects", "github_projects", "github.com", "tamma-bot", "ok"),
    ].filter((a) => !this.removedAccounts.has(String(a["account_id"])));
    return [...defaults, ...this.extraAccounts];
  }

  private accountBind(op: Op<"connector_account_bind">): unknown {
    const host = op.host?.trim() || (op.kind === "github" ? "github.com" : op.kind === "gitlab" ? "gitlab.com" : "linear.app");
    const login = op.username?.trim().split("@")[0] || "demo-user";
    const id = op.account_id ?? `${op.kind}.${login}`;
    const account = {
      account_id: id,
      kind: op.kind,
      host,
      api_base: `https://api.${host}`,
      principal: { id: `${id}-principal`, login },
      installation: null,
      username: op.username ?? null,
      label: op.label ?? null,
      credential_kind: op.credential_kind ?? "pat",
      scopes: op.scopes ?? [],
      vault: { backend: "file", generation: 1 },
      generation: 1,
      auth_status: "ok",
      status: "active",
      capabilities: { observed_at: this.iso(0), operations: { write: { readable: true, writable: true, reason: null } } },
      created_at: this.iso(0),
      updated_at: this.iso(0),
    };
    this.removedAccounts.delete(id);
    this.extraAccounts = [...this.extraAccounts.filter((a) => a["account_id"] !== id), account];
    return { account, status: "bound" };
  }

  private accountResources(op: Op<"connector_account_resources">): unknown {
    const account = this.accounts().find((a) => a["account_id"] === op.account_id);
    if (!account) return { account_id: op.account_id, kind: "github", resources: [] };
    const kind = String(account["kind"]);
    const resources =
      kind === "linear"
        ? [{ id: "linear", label: "All Linear teams & projects", kind: "linear", description: "Teams: ENG · 2 projects" }]
        : kind === "jira"
          ? [{ id: "jira_project:TAM", label: "TAM · Tamma", kind: "jira_project", description: "Tamma" }]
          : [{ id: "repo:Tam-ma/tamma-desktop", label: "Tam-ma/tamma-desktop", kind: "repo", description: "Desktop repository" }];
    return { account_id: op.account_id, kind, resources };
  }

  private accountStatus(op: Op<"connector_account_status">): unknown {
    const account = this.accounts().find((a) => a["account_id"] === op.account_id);
    if (!account) throw new TransportError("CONNECTOR.ACCOUNT.NOT_FOUND", `unknown connector account \`${op.account_id}\``);
    const expired = account["auth_status"] === "expired";
    const resource = account["kind"] === "linear" ? "linear" : account["kind"] === "jira" ? "jira:TAM" : account["kind"] === "github_projects" ? "github_project:PVT_roadmap" : null;
    return {
      account,
      probe: op.probe ? (expired ? { ok: false, code: "CONNECTOR.AUTH.EXPIRED", reason: "the token expired; re-bind the account" } : { ok: true }) : null,
      sync: resource ? [{ resource, cursor: "c-42", synced_at: new Date(this.syncedAt[resource] ?? this.now()).toISOString(), stale: this.now() - (this.syncedAt[resource] ?? 0) > 60 * MIN }] : [],
      budget: { remaining: expired ? 0 : 4_812, limit: 5_000 },
      mutations: expired ? { quarantined: 1 } : { settled: 14 },
    };
  }

  private stack(): Record<string, unknown> {
    const merged = this.stackStatus === "merged";
    return {
      stack_id: "stk-d8-6",
      name: "connectors-ui",
      trunk: "main",
      generation: merged ? 6 : 5,
      status: this.stackStatus,
      account_id: "gh-work",
      repo: "Tam-ma/tamma-desktop",
      legs: [
        { position: 0, branch: "feat/d8-6-accounts", parent: "main", tip_oid: "1a2b3c4d5e6f", base_oid: "0f0e0d0c0b0a", pr_number: 61, merge_state: "merged", merge_sha: "aa11bb22cc33" },
        { position: 1, branch: "feat/d8-6-stacks", parent: "feat/d8-6-accounts", tip_oid: "2b3c4d5e6f7a", base_oid: "1a2b3c4d5e6f", pr_number: 62, merge_state: merged ? "merged" : "pending", merge_sha: merged ? "bb22cc33dd44" : null },
        { position: 2, branch: "feat/d8-6-publishing", parent: "feat/d8-6-stacks", tip_oid: "3c4d5e6f7a8b", base_oid: "2b3c4d5e6f7a", pr_number: 63, merge_state: merged ? "merged" : "pending", merge_sha: merged ? "cc33dd44ee55" : null },
      ],
    };
  }

  private stackMerge(op: Op<"stack_merge">): unknown {
    if (op.stack_id !== "stk-d8-6") throw new TransportError("DAEMON.RPC_ERROR", `unknown stack \`${op.stack_id}\``);
    if (!op.confirmed) throw new TransportError("GOVERNANCE.CONFIRMATION_REQUIRED", "pr.merge needs human confirmation at dial 75");
    const reconciled = this.stackStatus === "interrupted" ? ["feat/d8-6-accounts"] : [];
    this.stackStatus = "merged";
    return { status: "merged", stack: this.stack(), reconciled, governance: { decision: "human_confirmed" } };
  }

  private linearPublish(op: Op<"linear_doc_publish">): unknown {
    if (!op.confirmed) throw new TransportError("GOVERNANCE.CONFIRMATION_REQUIRED", "tracker.issue.update needs human confirmation at dial 75");
    const doc = this.docs.find((d) => d.id === op.document_id);
    if (!doc) throw new TransportError("DAEMON.RPC_ERROR", `unknown document \`${op.document_id}\``);
    if (doc.state !== "accepted") throw new TransportError("PUBLISH.NOT_ACCEPTED", `only accepted revisions publish; \`${doc.id}\` is ${doc.state}`);
    const prior = this.publications.get(doc.id);
    const publication = prior ?? { id: `pub-${doc.id}`, revision: doc.revision };
    this.publications.set(doc.id, publication);
    return {
      status: prior ? "unchanged" : "created",
      publication: { publication_id: publication.id, account_id: op.account_id ?? "linear", linear_project_id: op.linear_project_id, source_key: `doc:${doc.id}`, remote_document_id: `lin-doc-${doc.id}`, title: op.title ?? doc.title, last_revision: `r${doc.revision}`, remote_version: "v1", status: "settled" },
    };
  }

  private lawhPublish(op: Op<"lawh_publish_document">): unknown {
    const version = (this.lawhVersions.get(op.document.document_id) ?? 0) + 1;
    this.lawhVersions.set(op.document.document_id, version);
    return { page: `doc-${op.document.document_id}`, version, documentId: op.document.document_id, documentType: op.document.document_type, url: `https://lawh.example.invalid/p/doc-${op.document.document_id}/v/${version}` };
  }
}
