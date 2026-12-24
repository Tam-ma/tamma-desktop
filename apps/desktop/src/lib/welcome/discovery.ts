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
import { i18n } from "../i18n/i18n.svelte";

export type DiscoveryState = "checking" | "ready" | "unavailable" | "missing";

export interface DiscoveryItem {
  id: string;
  label: string;
  state: DiscoveryState;
  /** Daemon reason / detail, already redacted. */
  detail: string;
}

/** The eight subscription CLIs the wizard looks for (D6-1 AC3). */
export const PROVIDER_CLIS = [
  { id: "claude", label: "Claude Code", match: ["claude", "anthropic"] },
  { id: "codex", label: "Codex", match: ["codex", "chatgpt", "openai"] },
  { id: "antigravity", label: "Antigravity", match: ["antigravity"] },
  { id: "kimi", label: "Kimi", match: ["kimi", "moonshot"] },
  { id: "glm", label: "GLM", match: ["glm", "zhipu"] },
  { id: "opencode", label: "OpenCode", match: ["opencode"] },
  { id: "cursor", label: "Cursor", match: ["cursor"] },
  { id: "gemini", label: "Gemini", match: ["gemini", "google"] },
] as const;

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
  if (error) return [{ id: "repos", label: i18n.t("welcome.step.repos"), state: "unavailable", detail: redactSecrets(error) }];
  if (worktrees === null) return [{ id: "repos", label: i18n.t("welcome.step.repos"), state: "checking", detail: "" }];
  const items: DiscoveryItem[] = projects.filter((p) => !p.scratch).map((p) => ({ id: `repo:${p.id}`, label: p.name, state: "ready" as const, detail: p.branch ?? "" }));
  for (const w of worktrees) {
    if (!items.some((i) => i.detail === w.branch)) items.push({ id: `wt:${w.worktree_id}`, label: w.worktree_id, state: "ready", detail: w.branch });
  }
  return items.length ? items : [{ id: "repos", label: i18n.t("welcome.step.repos"), state: "missing", detail: "" }];
}

function matches(cli: (typeof PROVIDER_CLIS)[number], a: ProviderAccount): boolean {
  const hay = `${a.provider} ${a.id} ${a.models.join(" ")}`.toLowerCase();
  return cli.match.some((m) => hay.includes(m));
}

/** CLIs: `ready` when an account is configured for the driver, `missing` otherwise. */
export function cliItems(accounts: readonly ProviderAccount[], loading: boolean): DiscoveryItem[] {
  return PROVIDER_CLIS.map((cli) => {
    if (loading) return { id: `cli:${cli.id}`, label: cli.label, state: "checking" as const, detail: "" };
    const found = accounts.filter((a) => matches(cli, a));
    return { id: `cli:${cli.id}`, label: cli.label, state: found.length ? ("ready" as const) : ("missing" as const), detail: found.map((a) => `${a.provider} ${a.account}`).join(", ") };
  });
}

/** Account health: active/standby → ready; exhausted/cooldown → unavailable with the reason. */
export function accountItems(accounts: readonly ProviderAccount[]): DiscoveryItem[] {
  return accounts.map((a) => ({
    id: `acct:${a.id}`,
    label: `${a.provider} ${a.account}`,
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
