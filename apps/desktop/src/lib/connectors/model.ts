/**
 * D8-6 connector, branch-stack and publication normalizers. Daemon payloads
 * are untrusted: every reader is defensive, credentials never survive
 * normalization (only the vault backend name), and the publish flow is a
 * small explicit state machine that cannot reach `publishing` without a
 * rendered preview and an explicit human confirmation.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";
import { redactSecrets, redactValue } from "../redact";

export type ConnectorKind = "github" | "gitlab" | "gitea" | "linear" | "jira" | "github_projects";
export const CONNECTOR_KINDS: readonly ConnectorKind[] = ["github", "gitlab", "gitea", "linear", "jira", "github_projects"];

export type BindableConnectorKind = "github" | "gitlab" | "gitea" | "linear" | "jira";
export type ConnectorCatalogId = "github" | "github-enterprise" | "gitlab" | "gitea" | "linear" | "jira";

export interface ConnectorCatalogItem {
  id: ConnectorCatalogId;
  kind: BindableConnectorKind;
  name: string;
  description: string;
  defaultHost?: string;
  hostRequired: boolean;
  hostEditable: boolean;
  hostLabel?: string;
  hostPlaceholder?: string;
  needsUsername: boolean;
  tokenLabel: string;
  tokenPlaceholder: string;
  tokenUrl?: string;
  tokenLinkLabel?: string;
  scopesSummary: string;
  permissions: readonly string[];
  defaultScopes: readonly string[];
  supportsGhCli?: boolean;
  manualResourceHint: string;
  manualResourcePrefix: "repo:" | "jira_project:" | "github_project:" | "";
}

export const GITHUB_FINE_GRAINED_TOKEN_URL = "https://github.com/settings/personal-access-tokens/new";

export const CONNECTOR_CATALOG: readonly ConnectorCatalogItem[] = [
  {
    id: "github",
    kind: "github",
    name: "GitHub",
    description: "Syncs pull requests, checks, code reviews, and GitHub Projects issues.",
    defaultHost: "github.com",
    hostRequired: false,
    hostEditable: false,
    needsUsername: false,
    tokenLabel: "Personal access token",
    tokenPlaceholder: "Paste a fine-grained GitHub token",
    tokenUrl: GITHUB_FINE_GRAINED_TOKEN_URL,
    tokenLinkLabel: "Create a token on GitHub",
    scopesSummary: "Fine-grained repository permissions (and optional Projects permission).",
    permissions: [
      "Contents: Read and write",
      "Pull requests: Read and write",
      "Issues: Read and write",
      "Checks: Read",
      "Actions: Read and write (optional, for rerunning checks)",
      "Metadata: Read",
      "Projects: Read and write (optional, for GitHub Projects)",
    ],
    defaultScopes: ["repo", "project"],
    supportsGhCli: true,
    manualResourceHint: "owner/repository",
    manualResourcePrefix: "repo:",
  },
  {
    id: "github-enterprise",
    kind: "github",
    name: "GitHub Enterprise",
    description: "Syncs pull requests, checks, and reviews from your self-hosted GitHub server.",
    hostRequired: true,
    hostEditable: true,
    hostLabel: "Server URL",
    hostPlaceholder: "github.company.com",
    needsUsername: false,
    tokenLabel: "Access token",
    tokenPlaceholder: "Paste a GitHub Enterprise access token",
    scopesSummary: "Required scopes: repo (plus project for GitHub Projects).",
    permissions: ["repo (pull requests, checks, and reviews)", "project (optional, for GitHub Projects)"],
    defaultScopes: ["repo", "project"],
    manualResourceHint: "owner/repository",
    manualResourcePrefix: "repo:",
  },
  {
    id: "gitlab",
    kind: "gitlab",
    name: "GitLab",
    description: "Syncs merge requests, pipelines, and inline code reviews.",
    defaultHost: "gitlab.com",
    hostRequired: false,
    hostEditable: true,
    hostLabel: "Server URL",
    hostPlaceholder: "gitlab.com or gitlab.company.com",
    needsUsername: false,
    tokenLabel: "Access token",
    tokenPlaceholder: "Paste a GitLab personal access token",
    scopesSummary: "Required scope: api (or read_api for read-only access).",
    permissions: ["api (merge requests, pipelines, and reviews)", "read_api (read-only alternative)"],
    defaultScopes: ["api"],
    manualResourceHint: "group/project",
    manualResourcePrefix: "repo:",
  },
  {
    id: "gitea",
    kind: "gitea",
    name: "Gitea",
    description: "Syncs pull requests, commit statuses, and reviews from Gitea or Forgejo.",
    hostRequired: true,
    hostEditable: true,
    hostLabel: "Server URL",
    hostPlaceholder: "codeberg.org or git.company.com",
    needsUsername: false,
    tokenLabel: "Access token",
    tokenPlaceholder: "Paste a Gitea or Forgejo access token",
    scopesSummary: "Required scopes: write:repository and read:user.",
    permissions: ["write:repository (pull requests and reviews)", "read:user (verify your account)"],
    defaultScopes: ["write:repository"],
    manualResourceHint: "owner/repository",
    manualResourcePrefix: "repo:",
  },
  {
    id: "linear",
    kind: "linear",
    name: "Linear",
    description: "Syncs teams, projects, milestones, cycles, issues, and documents.",
    defaultHost: "linear.app",
    hostRequired: false,
    hostEditable: false,
    needsUsername: false,
    tokenLabel: "API key",
    tokenPlaceholder: "Paste a Linear personal API key",
    scopesSummary: "Create a personal API key in Linear under Settings → Security & access → Personal API keys.",
    permissions: ["Read and write access for issues, projects, and documents"],
    defaultScopes: ["read", "write"],
    manualResourceHint: "linear",
    manualResourcePrefix: "",
  },
  {
    id: "jira",
    kind: "jira",
    name: "Jira",
    description: "Syncs Jira projects, sprints, issues, and workflow transitions.",
    hostRequired: true,
    hostEditable: true,
    hostLabel: "Site URL",
    hostPlaceholder: "your-team.atlassian.net",
    needsUsername: true,
    tokenLabel: "API token",
    tokenPlaceholder: "Paste your Atlassian API token",
    scopesSummary: "Use your Atlassian site URL, account email, and an API token from Atlassian Account → Security → API tokens.",
    permissions: ["Read projects, boards, sprints, and issues", "Transition issues when confirmed"],
    defaultScopes: [],
    manualResourceHint: "PROJ",
    manualResourcePrefix: "jira_project:",
  },
];

export function catalogEntry(id: ConnectorCatalogId): ConnectorCatalogItem {
  return CONNECTOR_CATALOG.find((c) => c.id === id) ?? CONNECTOR_CATALOG[0]!;
}

export function catalogIdForAccount(account: Pick<ConnectorAccount, "kind" | "host">): ConnectorCatalogId {
  if (account.kind === "github" || account.kind === "github_projects") {
    return account.host && account.host !== "github.com" ? "github-enterprise" : "github";
  }
  return account.kind;
}

export interface ConnectorResource {
  id: string;
  label: string;
  kind: string;
  description: string | null;
  repoId?: number | null;
}

export function normalizeResources(raw: unknown): ConnectorResource[] {
  return arr(obj(raw)["resources"]).flatMap((item) => {
    const o = obj(item);
    const id = s(o["id"]);
    if (!id) return [];
    const repoId = nOrNull(o["repo_id"]);
    return [
      {
        id,
        label: s(o["label"], id),
        kind: s(o["kind"], "repo"),
        description: sOrNull(o["description"]),
        ...(repoId !== null ? { repoId } : {}),
      },
    ];
  });
}

/**
 * Extracts `owner/repo` from a Git remote URL (HTTPS, `ssh://`, or SCP-like `git@host:owner/repo.git`).
 * When `expectedHost` is provided, returns `null` if the URL targets a different host.
 */
export function repoSlugFromRemoteUrl(remoteUrl: string, expectedHost?: string): string | null {
  const trimmed = remoteUrl.trim();
  if (!trimmed) return null;
  let host = "";
  let path = "";
  const scp = /^[^@\s/]+@([^:\s/]+):(.+)$/.exec(trimmed);
  if (scp) {
    host = scp[1]!.toLowerCase();
    path = scp[2]!;
  } else {
    try {
      const u = new URL(trimmed);
      host = u.hostname.toLowerCase();
      path = u.pathname.replace(/^\/+/, "");
    } catch {
      return null;
    }
  }
  const wantHost = expectedHost?.trim().toLowerCase().replace(/^https?:\/\//, "").replace(/\/.*$/, "");
  if (wantHost && host !== wantHost) return null;
  const cleaned = path.replace(/\/+$/, "").replace(/\.git$/i, "");
  const parts = cleaned.split("/").filter(Boolean);
  if (parts.length < 2) return null;
  return parts.join("/");
}

/** Strips any submitted credential value and standard token shapes before showing an error. */
export function sanitizeConnectorError(err: unknown, submittedSecret?: string): string {
  const raw = err instanceof Error ? err.message : String(err ?? "");
  let clean = redactSecrets(raw);
  const trimmed = submittedSecret?.trim();
  if (trimmed && clean.includes(trimmed)) {
    clean = clean.split(trimmed).join("[redacted]");
  }
  return clean.trim() || "Something went wrong. Please try again.";
}

export type SyncHealth = "healthy" | "stale" | "expired" | "degraded" | "unknown";

export interface ConnectorAccount {
  id: string;
  kind: ConnectorKind;
  host: string;
  login: string;
  username: string | null;
  authStatus: string;
  status: string;
  writable: boolean;
  writeReason: string | null;
  generation: number;
  updatedAt: string;
}

export interface AccountStatus {
  probe: { ok: boolean; code?: string; reason: string | null } | null;
  sync: { resource: string; syncedAt: number | null; stale: boolean }[];
  budget: { remaining: number; limit: number } | null;
  mutations: Record<string, number>;
}

export function normalizeAccounts(raw: unknown): ConnectorAccount[] {
  return arr(obj(raw)["accounts"]).flatMap((a) => {
    const o = obj(a);
    const kind = s(o["kind"]) as ConnectorKind;
    if (!CONNECTOR_KINDS.includes(kind)) return [];
    const write = obj(obj(obj(o["capabilities"])["operations"])["write"]);
    return [
      {
        id: s(o["account_id"]),
        kind,
        host: s(o["host"]),
        login: s(obj(o["principal"])["login"]),
        username: sOrNull(o["username"]),
        authStatus: s(o["auth_status"], "unknown"),
        status: s(o["status"], "active"),
        writable: write["writable"] === undefined ? true : b(write["writable"]),
        writeReason: sOrNull(write["reason"]),
        generation: n(o["generation"]),
        updatedAt: s(o["updated_at"]),
      },
    ];
  });
}

export function normalizeStatus(raw: unknown): AccountStatus {
  const o = obj(raw);
  const probe = o["probe"] === null || o["probe"] === undefined ? null : obj(o["probe"]);
  const budget = obj(o["budget"]);
  const mutations: Record<string, number> = {};
  for (const [k, v] of Object.entries(obj(o["mutations"]))) if (typeof v === "number") mutations[k] = v;
  const resources = new Map<string, AccountStatus["sync"][number]>();
  for (const cursor of arr(o["sync"])) {
    const x = obj(cursor);
    const resource = s(x["resource"]);
    const parsed = Date.parse(s(x["last_success_at"] ?? x["synced_at"]));
    const at = Number.isFinite(parsed) ? parsed : null;
    const previous = resources.get(resource);
    resources.set(resource, {
      resource,
      syncedAt: previous ? (previous.syncedAt === null || at === null ? null : Math.min(previous.syncedAt, at)) : at,
      stale: !!previous?.stale || b(x["stale"]) || !!x["last_error"] || x["bootstrap_state"] === "in_progress",
    });
  }
  return {
    probe: probe ? { ok: b(probe["ok"]), code: s(probe["code"]), reason: sOrNull(probe["reason"]) ? redactSecrets(s(probe["reason"])) : null } : null,
    sync: [...resources.values()],
    budget: typeof budget["limit"] === "number" ? { remaining: n(budget["remaining"]), limit: n(budget["limit"]) } : null,
    mutations,
  };
}

/** One honest health word per account (never "healthy" without evidence). */
export function healthOf(a: ConnectorAccount, st: AccountStatus | null): SyncHealth {
  if (a.authStatus === "expired" || st?.probe?.code === "CONNECTOR.AUTH.EXPIRED") return "expired";
  if (st?.probe?.ok === false) return "degraded";
  if (!st) return a.authStatus === "ok" ? "unknown" : "degraded";
  if ((st.mutations["quarantined"] ?? 0) > 0) return "degraded";
  if (st.sync.some((c) => c.stale)) return "stale";
  return a.authStatus === "ok" ? "healthy" : "degraded";
}

// -- Branch stacks ---------------------------------------------------------------

export interface StackLeg {
  position: number;
  branch: string;
  parent: string | null;
  tip: string;
  pr: number | null;
  mergeState: string;
}

export interface BranchStack {
  id: string;
  name: string;
  trunk: string;
  status: string;
  repo: string;
  accountId: string;
  generation: number;
  legs: StackLeg[];
}

export function normalizeStack(raw: unknown): BranchStack {
  const o = obj(raw);
  return {
    id: s(o["stack_id"]),
    name: s(o["name"]),
    trunk: s(o["trunk"], "main"),
    status: s(o["status"], "unknown"),
    repo: s(o["repo"]),
    accountId: s(o["account_id"]),
    generation: n(o["generation"]),
    legs: arr(o["legs"])
      .map((l) => {
        const x = obj(l);
        return { position: n(x["position"]), branch: s(x["branch"]), parent: sOrNull(x["parent"]), tip: s(x["tip_oid"]).slice(0, 12), pr: nOrNull(x["pr_number"]), mergeState: s(x["merge_state"], "pending") };
      })
      .sort((a, b2) => a.position - b2.position),
  };
}

export function normalizeStacks(raw: unknown): BranchStack[] {
  return arr(obj(raw)["stacks"]).map(normalizeStack);
}

/** A stack is resumable when a previous merge was interrupted or paused part-way. */
export function stackResumable(st: BranchStack): boolean {
  return (st.status === "interrupted" || st.status === "paused") && st.legs.some((l) => l.mergeState !== "merged");
}

export interface MergeOutcome {
  status: "merged" | "paused" | "unknown";
  reason: string | null;
  reconciled: string[];
  stack: BranchStack | null;
}

export function normalizeMerge(raw: unknown): MergeOutcome {
  const o = obj(raw);
  const status = s(o["status"]);
  return {
    status: status === "merged" || status === "paused" ? status : "unknown",
    reason: sOrNull(o["reason"]),
    reconciled: arr(o["reconciled"]).filter((x): x is string => typeof x === "string"),
    stack: o["stack"] ? normalizeStack(o["stack"]) : null,
  };
}

// -- Typed work documents (publication sources) ---------------------------------

export interface WorkDocument {
  id: string;
  type: string;
  revision: number;
  parentRevision: number | null;
  schemaVersion: number;
  digest: string;
  state: string;
  title: string;
  issueId: string;
  lineageId: string;
  inputIds: string[];
  createdAt: number | null;
  body: Record<string, unknown>;
}

/** `tamma_workflows::StoredDocument` (envelope in camelCase) → UI row. */
export function normalizeDocument(raw: unknown): WorkDocument | null {
  const o = obj(raw);
  const env = obj(o["envelope"]);
  const id = s(env["documentId"]);
  if (!id) return null;
  const body = obj(env["body"]);
  const created = Date.parse(s(env["createdAt"]));
  return {
    id,
    type: s(env["documentType"]),
    revision: n(env["revision"], 1),
    parentRevision: nOrNull(env["parentRevision"]),
    schemaVersion: n(env["schemaVersion"], 1),
    digest: s(env["contentDigest"]),
    state: s(o["state"], "draft"),
    title: s(body["title"]) || id,
    issueId: s(o["issue_id"]),
    lineageId: s(env["lineageId"]),
    inputIds: arr(env["inputIds"]).filter((x): x is string => typeof x === "string"),
    createdAt: Number.isFinite(created) ? created : null,
    body,
  };
}

export function normalizeDocuments(raw: unknown): WorkDocument[] {
  return arr(obj(raw)["documents"]).flatMap((d) => {
    const doc = normalizeDocument(d);
    return doc ? [doc] : [];
  });
}

// -- Proposal-safe publishing flow -------------------------------------------------

export type PublishDestination = "linear" | "forge" | "reading_room";
export const PUBLISH_DESTINATIONS: readonly PublishDestination[] = ["linear", "reading_room", "forge"];

/** Capability reasons for destinations this tammad cannot publish to (honest, never a dead button). */
export function destinationCapability(dest: PublishDestination, accounts: readonly ConnectorAccount[]): { available: boolean; reasonKey: string | null } {
  if (dest === "forge") return { available: false, reasonKey: "connectors.publish.forgeUnavailable" };
  if (dest === "linear") {
    const linear = accounts.find((a) => a.kind === "linear");
    if (!linear) return { available: false, reasonKey: "connectors.publish.noLinear" };
    if (!linear.writable) return { available: false, reasonKey: "connectors.publish.linearReadOnly" };
  }
  return { available: true, reasonKey: null };
}

export type PublishStep = "select" | "destination" | "preview" | "publishing" | "receipt" | "error";

export interface PublishFlow {
  step: PublishStep;
  documentId: string | null;
  destination: PublishDestination | null;
  /** Explicit human confirmation captured on the preview step. */
  confirmed: boolean;
  receipt: PublishReceipt | null;
  error: string | null;
}

export interface PublishReceipt {
  destination: PublishDestination;
  status: string;
  reference: string;
  url: string | null;
  at: number;
}

export const INITIAL_FLOW: PublishFlow = { step: "select", documentId: null, destination: null, confirmed: false, receipt: null, error: null };

export type FlowAction =
  | { type: "select"; documentId: string }
  | { type: "destination"; destination: PublishDestination }
  | { type: "confirm"; confirmed: boolean }
  | { type: "publish" }
  | { type: "receipt"; receipt: PublishReceipt }
  | { type: "fail"; error: string }
  | { type: "back" }
  | { type: "reset" };

/** Pure transition function; `publish` is refused without a preview + explicit confirmation. */
export function flowReduce(f: PublishFlow, a: FlowAction): PublishFlow {
  switch (a.type) {
    case "select":
      return { ...INITIAL_FLOW, step: "destination", documentId: a.documentId };
    case "destination":
      return f.documentId ? { ...f, step: "preview", destination: a.destination, confirmed: false, error: null } : f;
    case "confirm":
      return f.step === "preview" ? { ...f, confirmed: a.confirmed } : f;
    case "publish":
      return f.step === "preview" && f.confirmed && f.documentId && f.destination ? { ...f, step: "publishing", error: null } : f;
    case "receipt":
      return f.step === "publishing" ? { ...f, step: "receipt", receipt: a.receipt } : f;
    case "fail":
      return { ...f, step: "error", error: redactSecrets(a.error), confirmed: false };
    case "back":
      if (f.step === "preview" || f.step === "error") return { ...f, step: "destination", confirmed: false, error: null };
      if (f.step === "destination") return { ...INITIAL_FLOW };
      return f;
    case "reset":
      return { ...INITIAL_FLOW };
  }
}

export interface PreviewLine {
  kind: "add" | "ctx";
  text: string;
}

/**
 * Deterministic, redacted markdown preview of what will be published (the
 * renderer version is independent of the source schema; D8-6 tech notes).
 */
export const PREVIEW_RENDERER_VERSION = 1;

/**
 * Fail-closed publish guard: the preview is redacted, but the payload must
 * carry the exact digested body (and tammad renders Linear content itself
 * from the document id), so a document with credential-shaped content is
 * refused for every destination rather than published unredacted.
 */
export function containsSecrets(doc: Pick<WorkDocument, "title" | "body">): boolean {
  return redactSecrets(doc.title) !== doc.title || JSON.stringify(redactValue(doc.body)) !== JSON.stringify(doc.body);
}

export function renderPreview(doc: WorkDocument, dest: PublishDestination): PreviewLine[] {
  const body = redactValue(doc.body) as Record<string, unknown>;
  const lines: PreviewLine[] = [
    { kind: "ctx", text: `<!-- tamma:managed renderer=v${PREVIEW_RENDERER_VERSION} doc=${doc.id} rev=${doc.revision} -->` },
    { kind: "add", text: `# ${redactSecrets(doc.title)}` },
    { kind: "add", text: "" },
    { kind: "add", text: `> ${doc.type} · revision ${doc.revision} · schema v${doc.schemaVersion} · ${doc.state}` },
    { kind: "add", text: `> digest ${doc.digest.slice(0, 19)}…` },
    { kind: "add", text: "" },
  ];
  for (const [k, v] of Object.entries(body)) {
    if (k === "title") continue;
    const text = typeof v === "string" ? v : JSON.stringify(v);
    lines.push({ kind: "add", text: `**${k}**: ${text.slice(0, 400)}` });
  }
  lines.push({ kind: "ctx", text: dest === "linear" ? "<!-- provider-owned text outside managed sections is preserved -->" : "<!-- published to the local Reading Room (opaque-origin sandbox) -->" });
  return lines;
}

export function receiptFromLinear(raw: unknown, now: number): PublishReceipt {
  const o = obj(raw);
  const p = obj(o["publication"]);
  return { destination: "linear", status: s(o["status"], "unknown"), reference: s(p["publication_id"]), url: null, at: now };
}

export function receiptFromLawh(raw: unknown, now: number): PublishReceipt {
  const o = obj(raw);
  const url = sOrNull(o["url"]);
  return { destination: "reading_room", status: `v${n(o["version"], 1)}`, reference: s(o["page"]), url: url && url.startsWith("https://") ? url : null, at: now };
}
