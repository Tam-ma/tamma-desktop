/**
 * The Tamma Desktop GitHub App as Settings shows it (`brain_github_status`). The background
 * service holds the connection; this file only reads its answer defensively.
 */

export type GithubUpdates = "off" | "live" | "interval" | "retrying" | "paused";
export type GithubConnectStatus = "waiting" | "confirming" | "connected" | "cancelled" | "expired" | "failed";

export interface GithubRepo {
  projectId: string;
  projectName: string;
  repo: string;
  bound: boolean;
  problem: string | null;
}

export interface GithubConnect {
  id: string;
  status: GithubConnectStatus;
  installUrl: string | null;
  needsCode: boolean;
  message: string | null;
}

export interface GithubAppStatus {
  connected: boolean;
  installationId: number | null;
  repos: GithubRepo[];
  lastEventAtMs: number | null;
  updates: GithubUpdates;
  problem: string | null;
  connect: GithubConnect | null;
}

/** Only GitHub's own install page may be opened from here. */
export const INSTALL_URL_PREFIX = "https://github.com/apps/";

const UPDATES: readonly GithubUpdates[] = ["off", "live", "interval", "retrying", "paused"];
const CONNECT: readonly GithubConnectStatus[] = ["waiting", "confirming", "connected", "cancelled", "expired", "failed"];

function rec(v: unknown): Record<string, unknown> {
  return v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : {};
}
function str(v: unknown): string | null {
  return typeof v === "string" && v.length > 0 ? v : null;
}
function num(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

/** `https://github.com/apps/<slug>/installations/new[?query]` and nothing else. */
const INSTALL_URL = /^https:\/\/github\.com\/apps\/[a-z0-9-]{1,100}\/installations\/new(\?[^\s#@\\]*)?$/;

export function safeInstallUrl(v: unknown): string | null {
  const s = str(v);
  return s && s.length <= 2048 && INSTALL_URL.test(s) ? s : null;
}

export function normalizeGithubStatus(raw: unknown): GithubAppStatus {
  const r = rec(raw);
  const c = rec(r["connect"]);
  const connectStatus = CONNECT.find((s) => s === c["status"]);
  const updates = UPDATES.find((u) => u === r["updates"]) ?? "off";
  return {
    connected: r["connected"] === true,
    installationId: num(r["installation_id"]),
    repos: (Array.isArray(r["repos"]) ? r["repos"] : []).map((x) => {
      const o = rec(x);
      return {
        projectId: str(o["project_id"]) ?? "",
        projectName: str(o["project_name"]) ?? "",
        repo: str(o["repo"]) ?? "",
        bound: o["bound"] === true,
        problem: str(o["problem"]),
      };
    }),
    lastEventAtMs: num(r["last_event_at_ms"]),
    updates,
    problem: str(r["problem"]),
    connect: connectStatus
      ? {
          id: str(c["connect_id"]) ?? "",
          status: connectStatus,
          installUrl: safeInstallUrl(c["install_url"]),
          needsCode: c["needs_code"] === true,
          message: str(c["message"]),
        }
      : null,
  };
}

/** "just now", "5 minutes ago", "3 hours ago", "2 days ago". */
export function ago(ms: number, now = Date.now()): string {
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 60) return "just now";
  const units: [number, string][] = [
    [86_400, "day"],
    [3_600, "hour"],
    [60, "minute"],
  ];
  for (const [size, name] of units) {
    if (s >= size) {
      const n = Math.floor(s / size);
      return `${n} ${name}${n === 1 ? "" : "s"} ago`;
    }
  }
  return "just now";
}

export function updatesLabel(u: GithubUpdates): string {
  switch (u) {
    case "live":
      return "Arriving as they happen";
    case "interval":
      return "Checking about once a minute";
    case "retrying":
      return "Reconnecting…";
    case "paused":
      return "Paused";
    default:
      return "Off";
  }
}
