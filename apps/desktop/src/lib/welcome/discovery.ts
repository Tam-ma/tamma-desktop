/**
 * First-run local discovery model (Story D6-1). Pure: derives honest
 * per-source states from what the daemon actually reports — connection phase,
 * registered workspaces / `worktree.list`, configured provider accounts. No
 * fake progress: a source is `checking` only while its request is in flight,
 * and anything tammad does not expose is `unavailable` with the reason.
 */
import type { ConnectionState } from "../stores/daemon.svelte";
import type { LiveConnectionState, Project, ProviderAccount } from "../ipc/types";
import { redactSecrets } from "../redact";
import { formatAccountDisplayName } from "../stores/projection";
import { getProviderVersionLabel, type ProviderDetection } from "../components/settings/providers/providerStatus";

export type DiscoveryState = "checking" | "ready" | "unavailable" | "missing";

export interface DiscoveryItem {
  id: string;
  label: string;
  state: DiscoveryState;
  /** Daemon reason / detail, already redacted. */
  detail: string;
  /** For a coding tool: the driver whose check found it (or didn't). */
  driver?: string;
}

/** The eight subscription CLIs the wizard looks for (D6-1 AC3), with the driver whose check finds each. */
export const PROVIDER_CLIS = [
  { id: "claude", label: "Claude Code", driver: "claudeAgent", match: ["claude", "anthropic"] },
  { id: "codex", label: "Codex", driver: "codex", match: ["codex", "chatgpt", "openai"] },
  { id: "antigravity", label: "Antigravity", driver: "antigravity", match: ["antigravity"] },
  { id: "kimi", label: "Kimi", driver: "acpRegistry:kimi-code", match: ["kimi", "moonshot"] },
  { id: "glm", label: "GLM", driver: "acpRegistry:glm-acp-agent", match: ["glm", "zhipu"] },
  { id: "opencode", label: "OpenCode", driver: "opencode", match: ["opencode"] },
  { id: "cursor", label: "Cursor", driver: "cursor", match: ["cursor"] },
  { id: "gemini", label: "Gemini", driver: "gemini", match: ["gemini", "google"] },
] as const;

/** The drivers the providers step checks: each tool's own lookup (`provider.detect`). */
export const PROVIDER_CLI_DRIVERS: readonly string[] = PROVIDER_CLIS.map((c) => c.driver);

export function daemonItem(conn: ConnectionState, live: { state: LiveConnectionState; reason: string | null } | null): DiscoveryItem {
  if (conn.phase === "idle" || conn.phase === "connecting") return { id: "daemon", label: "Tamma", state: "checking", detail: "" };
  if (conn.phase === "error") return { id: "daemon", label: "Tamma", state: "unavailable", detail: redactSecrets(conn.error ?? "") };
  if (!live) return { id: "daemon", label: "Tamma", state: "unavailable", detail: redactSecrets(conn.note) };
  if (live && live.state !== "connected") return { id: "daemon", label: "Tamma", state: "unavailable", detail: redactSecrets(live.reason ?? live.state) };
  return { id: "daemon", label: "Tamma", state: "ready", detail: conn.daemonVersion ?? "" };
}

export interface WorktreeRow {
  worktree_id: string;
  branch: string;
}

/** Repositories: registered workspaces + the daemon's worktrees (`checking` while loading). */
export function repoItems(projects: readonly Project[], worktrees: readonly WorktreeRow[] | null, error: string | null): DiscoveryItem[] {
  if (error) return [{ id: "repos", label: "repositories", state: "unavailable", detail: redactSecrets(error) }];
  if (worktrees === null) return [{ id: "repos", label: "repositories", state: "checking", detail: "" }];
  const items: DiscoveryItem[] = projects.filter((p) => !p.scratch).map((p) => ({ id: `repo:${p.id}`, label: p.name, state: "ready" as const, detail: p.branch ?? "" }));
  for (const w of worktrees) {
    if (!items.some((i) => i.detail === w.branch)) items.push({ id: `wt:${w.worktree_id}`, label: w.worktree_id, state: "ready", detail: w.branch });
  }
  return items.length ? items : [{ id: "repos", label: "repositories", state: "missing", detail: "" }];
}

function matches(cli: (typeof PROVIDER_CLIS)[number], a: ProviderAccount): boolean {
  const hay = `${a.provider} ${a.id} ${a.models.join(" ")}`.toLowerCase();
  return cli.match.some((m) => hay.includes(m));
}

/**
 * CLIs, from each tool's own check (`detections`, by driver): `ready` when its program was
 * found (detail: its version, then the accounts set up for it), `missing` ("Not found") only
 * when the check ran and didn't find it, `checking` while it runs. Having no account yet is
 * never "not found". A tool whose check couldn't run (Tamma isn't reachable: `detections` is
 * `null`) counts as ready when it has an account, else `unavailable`.
 */
export function cliItems(
  accounts: readonly ProviderAccount[],
  detections: Readonly<Record<string, ProviderDetection>> | null,
  checking: boolean,
): DiscoveryItem[] {
  return PROVIDER_CLIS.map((cli) => {
    const item = (state: DiscoveryState, detail: string): DiscoveryItem => ({ id: `cli:${cli.id}`, label: cli.label, state, detail, driver: cli.driver });
    if (checking) return item("checking", "");
    const names = accounts.filter((a) => matches(cli, a)).map(accountName).join(", ");
    const detection = detections?.[cli.driver];
    // Not checked (Tamma unreachable, or this tool's check failed): its account still counts.
    if (!detection) return names ? item("ready", names) : item("unavailable", "");
    if (!detection.installed) return item("missing", "");
    return item("ready", [getProviderVersionLabel(detection.version), names].filter(Boolean).join(" · "));
  });
}

/**
 * Each tool's result for Welcome (by driver): its own check by name (`byDriver`), unless an
 * account set up with a program chosen by its file found it (`byAccount`, keyed by the
 * account's driver). A file the person chose then counts even where the check by name finds
 * nothing. `null` when no check answered.
 */
export function toolDetections(
  byDriver: readonly ProviderDetection[],
  byAccount: readonly { driver: string; detection: ProviderDetection | null }[],
): Record<string, ProviderDetection> | null {
  const out: Record<string, ProviderDetection> = Object.fromEntries(byDriver.map((d) => [d.driver, d]));
  for (const { driver, detection } of byAccount) {
    if (detection?.installed && !out[driver]?.installed) out[driver] = detection;
  }
  return Object.keys(out).length ? out : null;
}

/** An account's name: its label, or the provider's account with that label, never the two run together. */
function accountName(a: ProviderAccount): string {
  return formatAccountDisplayName(a.provider, a.account) || a.id;
}

/** Account health: active/standby → ready; exhausted/cooldown → unavailable with the reason. */
export function accountItems(accounts: readonly ProviderAccount[]): DiscoveryItem[] {
  return accounts.map((a) => ({
    id: `acct:${a.id}`,
    label: accountName(a),
    state: a.status === "active" || a.status === "standby" ? "ready" : "unavailable",
    detail: redactSecrets(`${a.plan} · ${a.status}`),
  }));
}

export const WELCOME_STEPS = ["daemon", "repos", "providers", "scratch", "dial", "theme"] as const;
export type WelcomeStep = (typeof WELCOME_STEPS)[number];
export const WELCOME_STORAGE_KEY = "tamma.desktop.welcome.v1";

export interface WelcomeProgress {
  done: WelcomeStep[];
  skipped: WelcomeStep[];
  finished: boolean;
}

export function loadProgress(storage: Storage | null): WelcomeProgress {
  try {
    const raw = JSON.parse(storage?.getItem(WELCOME_STORAGE_KEY) ?? "null") as unknown;
    if (raw && typeof raw === "object") {
      const r = raw as Record<string, unknown>;
      const steps = (v: unknown) => (Array.isArray(v) ? v.filter((s): s is WelcomeStep => (WELCOME_STEPS as readonly string[]).includes(s as string)) : []);
      return { done: steps(r["done"]), skipped: steps(r["skipped"]), finished: r["finished"] === true };
    }
  } catch {
    // fall through
  }
  return { done: [], skipped: [], finished: false };
}

export function saveProgress(storage: Storage | null, p: WelcomeProgress): void {
  try {
    storage?.setItem(WELCOME_STORAGE_KEY, JSON.stringify(p));
  } catch {
    // Best effort; resuming just starts at step one.
  }
}

/** Resume lands on the first step neither completed nor skipped (D6-1 AC9). */
export function resumeStep(p: WelcomeProgress): WelcomeStep {
  return WELCOME_STEPS.find((s) => !p.done.includes(s) && !p.skipped.includes(s)) ?? WELCOME_STEPS[0];
}
