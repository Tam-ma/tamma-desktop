/**
 * Settings → Automation → Sites and secrets: the secret scan's per-project hosts (H6).
 *
 * Approved hosts may receive a secret at level 55 instead of asking every time. Sites that
 * asked who is calling sit on the warn list (later requests ask) or the block list (later
 * requests are refused). Only the person grants, revokes or clears; agents can't.
 */
import { arr, n, obj, s, sOrNull } from "../ipc/daemon-ops";

export interface ApprovedHost {
  entryId: string;
  kind: "secret" | "lan";
  host: string;
  port: number | null;
  grantedAt: string;
}

export const CALLER_REASONS = ["set_cookie", "redirect", "auth_challenge", "flagged_send"] as const;
export type CallerReason = (typeof CALLER_REASONS)[number];

export interface ListedHost {
  entryId: string;
  host: string;
  list: "warn" | "block";
  reason: CallerReason;
  asks: number;
  updatedAt: string;
}

export interface NetHosts {
  approved: ApprovedHost[];
  listed: ListedHost[];
}

const isReason = (v: string): v is CallerReason => (CALLER_REASONS as readonly string[]).includes(v);

/** Reads `governance.hosts.list` defensively: rows without an id or host are dropped. */
export function parseNetHosts(raw: unknown): NetHosts {
  const v = obj(raw);
  const approved = arr(v["approved"]).flatMap((x): ApprovedHost[] => {
    const r = obj(x);
    const entryId = s(r["entry_id"]);
    const host = s(r["host"]);
    if (!entryId || !host) return [];
    const port = typeof r["port"] === "number" && r["port"] > 0 ? r["port"] : null;
    return [{ entryId, kind: r["kind"] === "lan" ? "lan" : "secret", host, port, grantedAt: s(r["granted_at"]) }];
  });
  const listed = arr(v["listed"]).flatMap((x): ListedHost[] => {
    const r = obj(x);
    const entryId = s(r["entry_id"]);
    const host = s(r["host"]);
    const reason = s(r["reason"]);
    if (!entryId || !host) return [];
    return [{
      entryId,
      host,
      // Anything unexpected reads as the stricter list.
      list: r["list"] === "warn" ? "warn" : "block",
      reason: isReason(reason) ? reason : "auth_challenge",
      asks: Math.max(1, n(r["asks"])),
      updatedAt: sOrNull(r["updated_at"]) ?? "",
    }];
  });
  return { approved, listed };
}

/** `host` or `host:port`, for display. */
export function hostLabel(h: { host: string; port: number | null }): string {
  return h.port === null ? h.host : `${h.host}:${h.port}`;
}
