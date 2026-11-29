/**
 * Phone-side projection model: what the E2EE sync layer writes into the local
 * cache and every surface reads (D7-4 D1 — screens never touch the wire).
 *
 * Times are Unix epoch milliseconds. Every collection is keyed by a stable id
 * so reconciliation swaps rows in place without losing scroll position.
 *
 * There is deliberately no terminal / PTY projection: mobile talks to the
 * resident `orc` and to structured governance cards only
 * (MOBILE-REMOTE-AND-E2EE-RELAY §6, owner decision).
 */

export type RouteKind = "lan" | "tailscale" | "tunnel" | "relay";
export type SurfaceKind = "desktop" | "mobile" | "cli" | "saas" | "orc";

// ---------------------------------------------------------------------------
// Inbox — Lawh decision pages and Task View approvals
// ---------------------------------------------------------------------------

export type DecisionSource = "lawh" | "task-view";

export interface DecisionOption {
  readonly id: string;
  readonly label: string;
}

export interface DecisionResolution {
  readonly by: SurfaceKind;
  readonly at: number;
  readonly verdict: string;
}

export interface DecisionCardData {
  readonly id: string;
  /** CAS revision: a response carries the revision it was decided against. */
  readonly revision: number;
  readonly source: DecisionSource;
  readonly projectId: string;
  readonly title: string;
  /** Subject document, e.g. "Review r-44 — PR #12". */
  readonly subject: string;
  /** Autonomy reason line: "dial 82: Design documents require human acceptance". */
  readonly whyLine: string;
  readonly dialAtEscalation: number;
  readonly createdAt: number;
  readonly severity: { readonly blocking: number; readonly advisory: number };
  /** Set for Always-Escalate floor actions (force-push, prod deploy, destructive delete). */
  readonly alwaysEscalate: { readonly actionClass: string } | null;
  /** Lawh vote options; empty for approve/reject Task View cards. */
  readonly options: readonly DecisionOption[];
  readonly workflowId: string | null;
  readonly diffRef: { readonly workflowId: string; readonly turnId: string } | null;
  readonly status: "pending" | "resolved";
  readonly resolution: DecisionResolution | null;
}

// ---------------------------------------------------------------------------
// Resident orc threads
// ---------------------------------------------------------------------------

export interface OrcMessage {
  readonly id: string;
  readonly role: "user" | "orc";
  readonly text: string;
  readonly at: number;
  /** The phone command that produced this message (dedupes the queue chip once applied). */
  readonly commandId: string | null;
}

export type SubThreadStatus = "silent" | "needs-intervention" | "settled";

export interface SubThread {
  readonly id: string;
  readonly title: string;
  readonly status: SubThreadStatus;
  readonly summary: string;
  readonly lastActivityAt: number;
  /** What orc is asking the human, when `needs-intervention`. */
  readonly question: string | null;
}

export interface OrcThread {
  readonly id: string;
  readonly projectId: string;
  readonly projectName: string;
  readonly messages: readonly OrcMessage[];
  readonly subThreads: readonly SubThread[];
  readonly activeTurnId: string | null;
}

// ---------------------------------------------------------------------------
// Workflows & turn-scoped diffs
// ---------------------------------------------------------------------------

export type WorkflowState = "running" | "suspended" | "waiting-input" | "escalated" | "done" | "error";
export type StageStatus = "pending" | "active" | "done" | "failed" | "skipped";
export type CheckStatus = "pending" | "pass" | "fail";

export interface WorkflowStage {
  readonly id: string;
  readonly name: string;
  readonly status: StageStatus;
}

export interface CiCheck {
  readonly name: string;
  readonly status: CheckStatus;
}

export interface WorkflowSummary {
  readonly id: string;
  readonly title: string;
  readonly projectId: string;
  readonly state: WorkflowState;
  readonly phase: string;
  /** Lifecycle-derived progress; `null` = unknown (never synthesised). */
  readonly progressPercent: number | null;
  readonly stages: readonly WorkflowStage[];
  readonly providerChain: readonly string[];
  readonly failovers: number;
  readonly pr: { readonly number: number; readonly checks: readonly CiCheck[] } | null;
  readonly turnIds: readonly string[];
  readonly updatedAt: number;
}

export interface DiffFileSummary {
  readonly fileId: string;
  readonly path: string;
  readonly additions: number;
  readonly deletions: number;
  readonly language: string | null;
}

export interface TurnDiff {
  readonly workflowId: string;
  readonly turnId: string;
  readonly turnLabel: string;
  readonly files: readonly DiffFileSummary[];
}

export interface DiffHunkLine {
  readonly kind: "add" | "del" | "ctx";
  readonly oldNo: number | null;
  readonly newNo: number | null;
  readonly text: string;
}

export interface DiffHunk {
  readonly header: string;
  readonly lines: readonly DiffHunkLine[];
}

export interface HunkPage {
  readonly fileId: string;
  readonly hunks: readonly DiffHunk[];
  readonly nextCursor: string | null;
  readonly bytes: number;
}

// ---------------------------------------------------------------------------
// Providers, quotas & cost
// ---------------------------------------------------------------------------

export type QuotaTier = "5h" | "weekly" | "monthly";
export type UsageProvenance = "upstream_probe" | "passive_telemetry" | "local_plan_limit";

export interface QuotaWindowData {
  readonly tier: QuotaTier;
  /** `null` while probing — rendered hatched "unknown", never zero. */
  readonly usedPercent: number | null;
  readonly resetsAt: number | null;
  readonly provenance: UsageProvenance | null;
}

export type AccountState = "active" | "in-use" | "exhausted" | "errored" | "unknown";

export interface ProviderAccount {
  readonly id: string;
  readonly displayName: string;
  readonly driver: string;
  /** Account accent slot `account1..8` (product-fixed, never Material You). */
  readonly accent: number;
  readonly state: AccountState;
  readonly inUseBy: string | null;
  readonly chainPosition: number;
  readonly windows: readonly QuotaWindowData[];
  /** Last `PROVIDER.QUOTA.RECOVERED` observation for this account. */
  readonly recoveredAt: number | null;
}

export interface FailoverEvent {
  readonly id: string;
  readonly fromAccountId: string;
  readonly toAccountId: string;
  readonly reason: "quota-exhausted" | "sustained-errors";
  readonly at: number;
  readonly status: "active" | "completed" | "reverted";
  readonly handoffId: string | null;
  readonly workflowId: string | null;
  readonly resetsAt: number | null;
}

export type CostProvenance = "actual" | "estimated" | "imputed";

export interface BudgetSnapshot {
  readonly period: "day" | "week" | "month";
  readonly capCents: number;
  /** Spend split by provenance (cents): billed, estimated from tokens, imputed for flat-rate plans. */
  readonly spendCents: Readonly<Record<CostProvenance, number>>;
}

// ---------------------------------------------------------------------------
// Devices & governance
// ---------------------------------------------------------------------------

export interface PairedDevice {
  readonly id: string;
  readonly label: string;
  readonly fingerprintPrefix: string;
  readonly lastSeenAt: number | null;
  readonly transport: RouteKind | null;
  readonly isThisDevice: boolean;
  readonly status: "active" | "revoked";
}

/** An always-escalate class's notch on the dial: automated iff dial >= allowedFrom (101 = never). */
export interface AutonomyTick {
  readonly actionClass: string;
  readonly label: string;
  readonly allowedFrom: number;
}

export interface AutonomyPolicyView {
  readonly value: number;
  readonly ticks: readonly AutonomyTick[];
}

// ---------------------------------------------------------------------------
// The cache
// ---------------------------------------------------------------------------

export interface SyncCursor {
  /** Host store identity: a change invalidates the cursor (snapshot required). */
  readonly storeId: string;
  readonly seq: number;
}

export interface Projections {
  readonly decisions: readonly DecisionCardData[];
  readonly threads: readonly OrcThread[];
  readonly workflows: readonly WorkflowSummary[];
  readonly diffs: readonly TurnDiff[];
  readonly accounts: readonly ProviderAccount[];
  readonly failovers: readonly FailoverEvent[];
  readonly budget: BudgetSnapshot | null;
  readonly devices: readonly PairedDevice[];
  readonly autonomy: AutonomyPolicyView;
}

export interface MobileCache extends Projections {
  readonly cursor: SyncCursor | null;
  readonly syncedAt: number | null;
}

export const EMPTY_PROJECTIONS: Projections = Object.freeze({
  decisions: [],
  threads: [],
  workflows: [],
  diffs: [],
  accounts: [],
  failovers: [],
  budget: null,
  devices: [],
  autonomy: { value: 75, ticks: [] },
});

export const EMPTY_CACHE: MobileCache = Object.freeze({ ...EMPTY_PROJECTIONS, cursor: null, syncedAt: null });

// ---------------------------------------------------------------------------
// Sync wire (decrypted, on-device only)
// ---------------------------------------------------------------------------

export type ProjectionDelta =
  | { readonly kind: "decision.upsert"; readonly seq: number; readonly decision: DecisionCardData }
  | { readonly kind: "thread.upsert"; readonly seq: number; readonly thread: OrcThread }
  | { readonly kind: "workflow.upsert"; readonly seq: number; readonly workflow: WorkflowSummary }
  | { readonly kind: "diff.upsert"; readonly seq: number; readonly diff: TurnDiff }
  | { readonly kind: "account.upsert"; readonly seq: number; readonly account: ProviderAccount }
  | { readonly kind: "failover.upsert"; readonly seq: number; readonly failover: FailoverEvent }
  | {
      readonly kind: "quota.recovered";
      readonly seq: number;
      readonly providerInstanceId: string;
      readonly recoveredAt: number;
    }
  | { readonly kind: "budget.set"; readonly seq: number; readonly budget: BudgetSnapshot }
  | { readonly kind: "device.upsert"; readonly seq: number; readonly device: PairedDevice }
  | { readonly kind: "policy.changed"; readonly seq: number; readonly value: number };

export type SyncResponse =
  | {
      readonly storeId: string;
      readonly mode: "delta";
      readonly events: readonly ProjectionDelta[];
      readonly highWater: number;
    }
  | {
      readonly storeId: string;
      readonly mode: "snapshot";
      readonly snapshot: Projections;
      readonly highWater: number;
    };
