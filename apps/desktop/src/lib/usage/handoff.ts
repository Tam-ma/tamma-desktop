/**
 * `ContextHandoff` (D3 artifact) → inspectable summary for the D6-4 drawer.
 * The provider-native thread handle is reduced to "retained / fresh thread":
 * the raw native session id never leaves this function.
 */
import { arr, n, obj, s, sOrNull } from "../ipc/daemon-ops";
import type { FailoverEntry, FailoverReason, ProviderAccount } from "../ipc/types";
import { redactSecrets } from "../redact";

export interface HandoffSummary {
  id: string;
  workflowId: string;
  target: string;
  strategy: string;
  coveredRuns: number[];
  throughOrdinal: number;
  checkpointId: string | null;
  summary: string;
  generator: string;
  status: string;
  createdAt: number | null;
  /** True when the daemon keeps a native thread to resume (its id is never shown). */
  nativeThreadRetained: boolean;
}

export function normalizeHandoff(raw: unknown): HandoffSummary {
  const o = obj(raw);
  const created = n(o["created_at_ms"], Number.NaN);
  return {
    id: s(o["handoff_id"]),
    workflowId: s(o["workflow_id"]),
    target: s(o["target_instance_id"]),
    strategy: s(o["strategy"], "unknown"),
    coveredRuns: arr(o["covered_runs"]).filter((x): x is number => typeof x === "number"),
    throughOrdinal: n(o["through_ordinal"]),
    checkpointId: sOrNull(o["checkpoint_id"]),
    summary: redactSecrets(s(o["summary"])),
    generator: s(o["generator"]),
    status: s(o["status"], "planned"),
    createdAt: Number.isFinite(created) ? created : null,
    nativeThreadRetained: typeof o["target_native_thread_id"] === "string" && (o["target_native_thread_id"] as string).length > 0,
  };
}

/** Manual and automatic switches are labelled differently everywhere (D6-4 AC4). */
export function switchKind(reason: FailoverReason): "manual" | "automatic" | "recovered" {
  if (reason === "manual") return "manual";
  if (reason === "recovered") return "recovered";
  return "automatic";
}

/** Newest-first failover timeline. */
export function timeline(entries: readonly FailoverEntry[]): FailoverEntry[] {
  return entries.slice().sort((a, b) => b.at - a.at);
}

const COMPANY_ALIASES: Readonly<Record<string, string>> = {
  claude: "anthropic",
  "claude code": "anthropic",
  anthropic: "anthropic",
  codex: "openai",
  chatgpt: "openai",
  openai: "openai",
  "codex / astra": "openai",
  gemini: "google",
  google: "google",
  antigravity: "google",
  kimi: "moonshot",
  moonshot: "moonshot",
  glm: "zhipu",
  zhipu: "zhipu",
  cursor: "cursor",
  opencode: "opencode",
};

function normalizeCompany(raw: string | null | undefined): string | null {
  const cleaned = raw?.trim().toLowerCase() ?? "";
  if (!cleaned) return null;
  if (cleaned in COMPANY_ALIASES) return COMPANY_ALIASES[cleaned]!;
  const prefix = cleaned.split(/[:/\-\s]/)[0] ?? "";
  if (prefix && prefix in COMPANY_ALIASES) return COMPANY_ALIASES[prefix]!;
  return prefix || cleaned;
}

/** Resolves the company behind an account id (e.g. `claude-work` → `"anthropic"`). */
export function accountCompany(id: string, accounts: readonly ProviderAccount[]): string | null {
  const acct = accounts.find((a) => a.id === id);
  if (acct?.subscriptionCompany) return normalizeCompany(acct.subscriptionCompany);
  if (acct?.provider) return normalizeCompany(acct.provider);
  return normalizeCompany(id);
}

/** True only when `fromId` and `toId` belong to DIFFERENT companies. */
export function isDifferentCompanySwitch(
  fromId: string,
  toId: string,
  accounts: readonly ProviderAccount[],
): boolean {
  const fromCo = accountCompany(fromId, accounts);
  const toCo = accountCompany(toId, accounts);
  return Boolean(fromCo && toCo && fromCo !== toCo);
}

/**
 * True only when a `recovered` failover switches back between DIFFERENT companies.
 * Same-company account switches must never display "Back on {account}" wording.
 */
export function isCrossCompanyRecovery(
  entry: FailoverEntry | null | undefined,
  accounts: readonly ProviderAccount[],
): boolean {
  return Boolean(entry && entry.reason === "recovered" && isDifferentCompanySwitch(entry.from, entry.to, accounts));
}
