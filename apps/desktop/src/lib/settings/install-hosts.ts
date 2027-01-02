/**
 * Settings → Automation → Sites and secrets: person-added package install sites (TAM-174).
 * Each entry applies either to one project or the whole computer; only the person changes them.
 */

export type InstallHostScope = "project" | "computer";

export interface InstallHostEntry {
  entryId: string;
  scope: InstallHostScope;
  projectId: string | null;
  host: string;
  port: number;
  allowPrivate: boolean;
  grantedAt: string;
  grantedBy: string;
}

export interface InstallHostsState {
  defaultScope: InstallHostScope;
  defaults: string[];
  hosts: InstallHostEntry[];
}

export function formatInstallHost(host: string, port: number): string {
  const formattedHost = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  return `${formattedHost}:${port}`;
}

export function parseInstallHosts(raw: unknown): InstallHostsState {
  const o = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  const defaultScope: InstallHostScope = o["default_scope"] === "computer" ? "computer" : "project";
  const defaults = Array.isArray(o["defaults"])
    ? o["defaults"].filter((d): d is string => typeof d === "string" && d.length > 0)
    : [];
  const hosts = Array.isArray(o["hosts"])
    ? o["hosts"].flatMap((item): InstallHostEntry[] => {
        if (!item || typeof item !== "object") return [];
        const r = item as Record<string, unknown>;
        if (typeof r["entry_id"] !== "string" || typeof r["host"] !== "string") return [];
        const scope: InstallHostScope = r["scope"] === "computer" ? "computer" : "project";
        const port = typeof r["port"] === "number" && r["port"] >= 1 && r["port"] <= 65535 ? Math.trunc(r["port"]) : 443;
        return [
          {
            entryId: r["entry_id"],
            scope,
            projectId: typeof r["project_id"] === "string" && r["project_id"].length > 0 ? r["project_id"] : null,
            host: r["host"],
            port,
            allowPrivate: r["allow_private"] === true,
            grantedAt: typeof r["granted_at"] === "string" ? r["granted_at"] : "",
            grantedBy: typeof r["granted_by"] === "string" ? r["granted_by"] : "",
          },
        ];
      })
    : [];
  return { defaultScope, defaults, hosts };
}
