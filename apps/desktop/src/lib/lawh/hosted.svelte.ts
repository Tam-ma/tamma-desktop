/**
 * Hosted Lawh in the Decisions tab (Tamma account only): which pages are on hosted Lawh, the
 * signed content URL for the in-app frame, "Open in browser" (a one-time sign-in link), the
 * sync state (hosted, or queued while offline) and in-app comments.
 *
 * Every value comes from tammad (`lawh.hosted_*`); nothing here talks to hosted Lawh directly.
 */
import { safeHttpsLink } from "@tamma/lawh-viewer";
import type { MessageKey } from "../i18n/catalog.en";
import type { DaemonOp } from "../ipc/daemon-ops";
import { toTransportError } from "../ipc/transport";
import { openExternal } from "../shell/open-external";
import { daemon } from "../stores/daemon.svelte";
import { lawhAccess } from "./access.svelte";

/** tammad: the account has no hosted workspace, so there is nothing to export. */
export const NO_HOSTED_DATA = "LAWH.HOSTED.NO_DATA";

export type HostedState = "hosted" | "queued" | "blocked" | "failed" | "local";

export interface HostedView {
  state: HostedState;
  /** Signed, short-lived URL on the hosted content origin (only when the page is on hosted Lawh). */
  contentUrl: string | null;
  contentOrigin: string | null;
  /** The page on the hosted web app (shown, never opened directly: opening signs in first). */
  webUrl: string | null;
  online: boolean;
  pending: number;
  blocked: number;
}

export interface HostedStatus {
  configured: boolean;
  signedIn: boolean;
  /** The account turned "Decisions on the web" on. */
  optedIn: boolean;
  linked: boolean;
  online: boolean;
  pending: number;
  blocked: number;
  failed: number;
}

const STATES: readonly HostedState[] = ["hosted", "queued", "blocked", "failed", "local"];

function rec(v: unknown): Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : {};
}
function num(v: unknown): number {
  return typeof v === "number" && Number.isFinite(v) && v >= 0 ? Math.trunc(v) : 0;
}
/** An https origin, or null. */
function origin(v: unknown): string | null {
  if (typeof v !== "string") return null;
  const href = safeHttpsLink(v);
  return href ? new URL(href).origin : null;
}

export function normalizeHostedView(raw: unknown): HostedView {
  const o = rec(raw);
  const state = STATES.includes(o["state"] as HostedState) ? (o["state"] as HostedState) : "local";
  const contentOrigin = origin(o["contentOrigin"]);
  const url = typeof o["contentUrl"] === "string" ? safeHttpsLink(o["contentUrl"]) : null;
  // The frame URL must sit on the reported content origin, or neither is used.
  const pinned = contentOrigin && url && new URL(url).origin === contentOrigin ? url : null;
  const web = typeof o["webUrl"] === "string" ? safeHttpsLink(o["webUrl"]) : null;
  return {
    state,
    contentUrl: pinned,
    contentOrigin: pinned ? contentOrigin : null,
    webUrl: web,
    online: o["online"] === true,
    pending: num(o["pending"]),
    blocked: num(o["blocked"]),
  };
}

export function normalizeHostedStatus(raw: unknown): HostedStatus {
  const o = rec(raw);
  return {
    configured: o["configured"] === true,
    signedIn: o["signedIn"] === true,
    optedIn: o["optedIn"] === true,
    linked: o["linked"] === true,
    online: o["online"] === true,
    pending: num(o["pending"]),
    blocked: num(o["blocked"]),
    failed: num(o["failed"]),
  };
}

/** The sync chip for one page (copy keys under `lawh.sync.*`). */
export function syncChip(view: HostedView | null, status: HostedStatus | null): { key: MessageKey; tone: "ok" | "warn" | "danger" | "muted"; count: number } {
  if (!status?.configured) return { key: "lawh.sync.localOnly", tone: "muted", count: 0 };
  if (!view) return { key: "lawh.sync.checking", tone: "muted", count: 0 };
  switch (view.state) {
    case "hosted":
      return { key: "lawh.sync.hosted", tone: "ok", count: 0 };
    case "blocked":
      return { key: "lawh.sync.blocked", tone: "danger", count: view.blocked };
    case "failed":
      return { key: "lawh.sync.failed", tone: "danger", count: 0 };
    default:
      return { key: view.online ? "lawh.sync.sending" : "lawh.sync.queued", tone: "warn", count: view.pending };
  }
}

class HostedLawh {
  status = $state<HostedStatus | null>(null);
  views = $state<Record<string, HostedView>>({});
  error = $state<string | null>(null);
  /** The workspace each loaded view was read in (so "Sync now" can reload it). */
  private viewWorkspace: Record<string, string | undefined> = {};

  /** Sign-out or another account: nothing read for the previous account stays on screen. */
  forget(): void {
    this.status = null;
    this.views = {};
    this.viewWorkspace = {};
    this.error = null;
  }

  private call(op: DaemonOp): Promise<unknown> {
    return daemon.request("daemon_call", { op });
  }

  async refreshStatus(): Promise<void> {
    if (!lawhAccess.signedIn) {
      this.status = null;
      return;
    }
    try {
      const raw = await this.call({ op: "lawh_hosted_status" });
      const status = normalizeHostedStatus(raw);
      if (!lawhAccess.signedIn) return;
      this.status = status;
      // Only a status that states the choice changes it; it starts off (nothing is sent) and
      // tammad refuses every hosted call until the account turned it on.
      if (typeof rec(raw)["optedIn"] === "boolean") lawhAccess.enabled = status.optedIn;
    } catch {
      this.status = null;
    }
  }

  /** Reads the signed-in account's choice (the status carries it). */
  async loadChoice(): Promise<void> {
    await this.refreshStatus();
  }

  /** Busy while the choice, an export or an erasure is in flight. */
  busy = $state(false);
  /** Where the last export was saved (shown, never opened by itself). */
  exportedTo = $state<string | null>(null);
  /** The last data-rights outcome: `erased-workspace`, `erased-account`, or null. */
  erased = $state<"workspace" | "account" | null>(null);
  rightsError = $state<string | null>(null);
  /** The account has nothing on the web (never turned on, or already deleted). */
  nothingHosted = $state(false);

  /** Turns "Decisions on the web" on or off for this account. Off stops uploads at once. */
  async setChoice(enabled: boolean): Promise<void> {
    if (!lawhAccess.signedIn || this.busy) return;
    this.busy = true;
    this.rightsError = null;
    try {
      const status = normalizeHostedStatus(await this.call({ op: "lawh_hosted_consent", enabled }));
      lawhAccess.enabled = status.optedIn;
      if (!status.optedIn) this.forget();
      this.status = status;
    } catch (e) {
      this.rightsError = toTransportError(e).message;
    } finally {
      this.busy = false;
    }
  }

  /** Saves everything the web copy holds (pages, files, decisions, answers, comments, activity,
   * receipts) to the Downloads folder. */
  async exportData(): Promise<void> {
    if (!lawhAccess.signedIn || this.busy) return;
    this.busy = true;
    this.rightsError = null;
    this.exportedTo = null;
    this.nothingHosted = false;
    try {
      const out = rec(await this.call({ op: "lawh_hosted_export" }));
      this.exportedTo = typeof out["path"] === "string" ? out["path"] : null;
    } catch (e) {
      const err = toTransportError(e);
      if (err.code === NO_HOSTED_DATA) this.nothingHosted = true;
      else this.rightsError = err.message;
    } finally {
      this.busy = false;
    }
  }

  /** Deletes the web copy (`workspace`) or this person's data in it (`account`) for good, clears
   * the local queue and turns web decisions off. The caller has already confirmed. */
  async erase(scope: "workspace" | "account"): Promise<boolean> {
    if (!lawhAccess.signedIn || this.busy) return false;
    this.busy = true;
    this.rightsError = null;
    this.erased = null;
    try {
      await this.call({ op: scope === "workspace" ? "lawh_hosted_delete_workspace" : "lawh_hosted_delete_account", confirmed: true });
      lawhAccess.enabled = false;
      this.forget();
      this.erased = scope;
      return true;
    } catch (e) {
      this.rightsError = toTransportError(e).message;
      return false;
    } finally {
      this.busy = false;
    }
  }

  /** Loads the hosted view of a page (keyed by page id). */
  async view(pageId: string, workspace?: string): Promise<HostedView | null> {
    if (!lawhAccess.on) return null;
    this.viewWorkspace[pageId] = workspace;
    try {
      const v = normalizeHostedView(await this.call({ op: "lawh_hosted_view", page: pageId, ...(workspace ? { workspace } : {}) }));
      // Signed out (or switched account) while this was in flight: drop it.
      if (!lawhAccess.on || !(pageId in this.viewWorkspace)) return null;
      this.views[pageId] = v;
      return v;
    } catch {
      return null;
    }
  }

  /** "Open in browser": a one-time sign-in link to the page on hosted Lawh. */
  async openInBrowser(pageId?: string): Promise<void> {
    this.error = null;
    try {
      const out = rec(await this.call({ op: "lawh_hosted_open", ...(pageId ? { page: pageId } : {}) }));
      const url = typeof out["url"] === "string" ? safeHttpsLink(out["url"]) : null;
      if (!url) throw new Error("Hosted Lawh did not return a link.");
      await openExternal(url);
    } catch (e) {
      this.error = toTransportError(e).message;
    }
  }

  /** Posts a comment on the page; it reaches hosted Lawh now, or once back online. */
  async comment(pageId: string, body: string, workspace?: string): Promise<boolean> {
    this.error = null;
    try {
      await this.call({ op: "lawh_comment_post", page: pageId, body, ...(workspace ? { workspace } : {}) });
      void this.view(pageId, workspace);
      void this.refreshStatus();
      return true;
    } catch (e) {
      this.error = toTransportError(e).message;
      return false;
    }
  }

  /** Runs a sync pass now, then reloads every page view on screen (chip and frame update). */
  async syncNow(): Promise<void> {
    if (!lawhAccess.on) return;
    try {
      this.status = normalizeHostedStatus(await this.call({ op: "lawh_hosted_sync" }));
    } catch {
      /* the chip keeps its last state */
    }
    await Promise.all(Object.entries(this.viewWorkspace).map(([pageId, workspace]) => this.view(pageId, workspace)));
  }
}

export const hostedLawh = new HostedLawh();
