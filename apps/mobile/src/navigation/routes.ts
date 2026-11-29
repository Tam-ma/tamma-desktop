/**
 * The five primary surfaces and the `tamma://` deep-link router. Notification,
 * Live Activity and widget taps use the same routes and always land on the
 * exact object, never a tab root (UX §7).
 *
 * There is no terminal surface: `tamma://terminal` and any PTY route are not
 * routes (MOBILE-REMOTE §6 owner decision).
 */

export const TABS = ["inbox", "orc", "workflows", "quotas", "settings"] as const;
export type TabId = (typeof TABS)[number];

export const TAB_LABELS: Readonly<Record<TabId, string>> = Object.freeze({
  inbox: "Inbox",
  orc: "orc",
  workflows: "Workflows",
  quotas: "Quotas",
  settings: "Settings",
});

export type Route =
  | { readonly tab: "inbox"; readonly decisionId: string | null }
  | { readonly tab: "orc"; readonly threadId: string | null; readonly subThreadId: string | null }
  | { readonly tab: "workflows"; readonly workflowId: string | null; readonly view: "detail" | "pr" | "diff" | null; readonly turnId: string | null }
  | { readonly tab: "quotas"; readonly failoverId: string | null }
  | { readonly tab: "settings"; readonly section: "pairing" | "devices" | "queue" | "privacy" | "notifications" | null };

const ID = /^[A-Za-z0-9_.:-]{1,128}$/;
const SETTINGS_SECTIONS = new Set(["pairing", "devices", "queue", "privacy", "notifications"]);

function splitQuery(rest: string): { path: string[]; query: Map<string, string> } {
  const q = rest.indexOf("?");
  const pathPart = q === -1 ? rest : rest.slice(0, q);
  const query = new Map<string, string>();
  if (q !== -1) {
    for (const kv of rest.slice(q + 1).split("&")) {
      const eq = kv.indexOf("=");
      if (eq > 0) {
        try {
          query.set(decodeURIComponent(kv.slice(0, eq)), decodeURIComponent(kv.slice(eq + 1)));
        } catch {
          /* ignore malformed pair */
        }
      }
    }
  }
  const path = pathPart.split("/").filter((s) => s.length > 0);
  return { path, query };
}

const id = (value: string | undefined): string | null => (value !== undefined && ID.test(value) ? value : null);

/** Parse a deep link; `null` for anything that is not one of the routes below. */
export function parseDeepLink(url: string): Route | null {
  if (!url.startsWith("tamma://")) return null;
  const { path, query } = splitQuery(url.slice("tamma://".length));
  const [head, a, b, c] = path;
  switch (head) {
    case "inbox":
      return path.length === 1 ? { tab: "inbox", decisionId: null } : null;
    case "decision": {
      const decisionId = id(a);
      return decisionId && path.length === 2 ? { tab: "inbox", decisionId } : null;
    }
    case "orc": {
      if (path.length === 1) return { tab: "orc", threadId: null, subThreadId: null };
      const threadId = id(a);
      if (!threadId) return null;
      if (path.length === 2) return { tab: "orc", threadId, subThreadId: null };
      const subThreadId = b === "sub" ? id(c) : null;
      return subThreadId && path.length === 4 ? { tab: "orc", threadId, subThreadId } : null;
    }
    case "workflows":
      return path.length === 1 ? { tab: "workflows", workflowId: null, view: null, turnId: null } : null;
    case "workflow": {
      const workflowId = id(a);
      if (!workflowId) return null;
      if (path.length === 2) return { tab: "workflows", workflowId, view: "detail", turnId: null };
      if (b === "pr" && path.length === 3) return { tab: "workflows", workflowId, view: "pr", turnId: null };
      const turnId = b === "diff" ? id(c) : null;
      return turnId && path.length === 4 ? { tab: "workflows", workflowId, view: "diff", turnId } : null;
    }
    case "quotas":
    case "cost":
      return path.length === 1 ? { tab: "quotas", failoverId: id(query.get("failover")) } : null;
    case "settings": {
      if (path.length === 1) return { tab: "settings", section: null };
      return a && SETTINGS_SECTIONS.has(a) && path.length === 2
        ? { tab: "settings", section: a as "pairing" | "devices" | "queue" | "privacy" | "notifications" }
        : null;
    }
    default:
      return null;
  }
}

export const links = {
  decision: (id: string) => `tamma://decision/${id}`,
  thread: (id: string) => `tamma://orc/${id}`,
  subThread: (threadId: string, subId: string) => `tamma://orc/${threadId}/sub/${subId}`,
  workflow: (id: string) => `tamma://workflow/${id}`,
  workflowPr: (id: string) => `tamma://workflow/${id}/pr`,
  turnDiff: (id: string, turnId: string) => `tamma://workflow/${id}/diff/${turnId}`,
  failover: (id: string) => `tamma://quotas?failover=${encodeURIComponent(id)}`,
  settings: (section?: string) => (section ? `tamma://settings/${section}` : "tamma://settings"),
} as const;
