/**
 * The first-run question: when some kind of work has no ranked accounts yet, starting a run
 * asks the person to choose (or accept the suggested order) instead of silently sending
 * everything to one account.
 */
import { i18n } from "../i18n/i18n.svelte";
import type { DaemonOp } from "../ipc/daemon-ops";
import { toTransportError } from "../ipc/transport";
import { parseRolesView, roleNameKey, suggestedRankings, type RolesView } from "./roles";

/** The refusal Tamma gives when some work it would start has no ranked accounts. */
export const NEEDS_RANKING = "ROLES.NEEDS_RANKING";

/** Whether a failed start was refused for want of a ranking (see [`NEEDS_RANKING`]). */
export function needsRanking(cause: unknown): boolean {
  return toTransportError(cause).code === NEEDS_RANKING;
}

interface Caller {
  call(op: DaemonOp): Promise<unknown>;
}
interface Navigator {
  showSettings(section: "ai-accounts", page?: string): void;
  notice: { level: "info" | "error"; message: string; action?: { label: string; run: () => void } } | null;
}

/** Remembers, on this computer, which upgrade notice the person has already seen. */
interface Seen {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

const SETUP_NOTICE_KEY = "tamma.roles.setupNoticeSeen";
/** The newest roles revision whose appended accounts were announced on this computer. */
const APPENDED_SEEN_KEY = "tamma.roles.appendedSeen";

function storage(): Seen | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/** The Settings page id of AI accounts → Roles. */
export const ROLES_PAGE = "roles";

export class RolesPrompt {
  open = $state(false);
  view = $state<RolesView | null>(null);
  busy = $state(false);
  error = $state<string | null>(null);
  private resolve: ((go: boolean) => void) | null = null;

  constructor(
    private readonly daemon: Caller,
    private readonly ui: Navigator,
    private readonly seen: Seen | null = storage(),
  ) {}

  /**
   * After an upgrade Tamma set up the new kinds of work from the person's existing choices:
   * says so once (on this computer), pointing to Roles. The Roles page keeps a note until
   * they save. Also says once when a signed-in account was added as the last fallback of
   * saved roles. Never throws: a notice is not worth failing anything for.
   */
  async announceSetup(): Promise<void> {
    let view: RolesView;
    try {
      view = parseRolesView(await this.daemon.call({ op: "roles_get" }));
    } catch {
      return;
    }
    const appended = this.appendedNotice(view);
    if (view.setupNotice.length === 0 && view.unusedProjectOrders.length === 0 && view.merged.length === 0) {
      if (appended) this.ui.notice = appended;
      return;
    }
    const signature = `${view.setupNotice.join(",")}|${view.unusedProjectOrders.join(",")}|${view.merged.map((m) => `${m.role}@${m.project ?? ""}`).join(",")}`;
    try {
      if (this.seen?.getItem(SETUP_NOTICE_KEY) === signature) {
        if (appended) this.ui.notice = appended;
        return;
      }
      this.seen?.setItem(SETUP_NOTICE_KEY, signature);
    } catch {
      // Unreadable storage: show it this time.
    }
    const parts = [
      ...(appended ? [appended.message] : []),
      ...(view.setupNotice.length ? [i18n.t("roles.setupNotice")] : []),
      ...(view.unusedProjectOrders.length ? [i18n.t("roles.unusedProjectsNotice")] : []),
      ...(view.merged.length ? [i18n.t("roles.mergedNotice", { roles: [...new Set(view.merged.map((m) => i18n.t(roleNameKey(m.role))))].join(" · ") })] : []),
    ];
    this.ui.notice = { level: "info", message: parts.join(" "), ...(appended?.action ? { action: appended.action } : {}) };
  }

  /** "Added <account> as the last fallback in N roles", once per append, with a link to Roles. */
  private appendedNotice(view: RolesView): { level: "info"; message: string; action: { label: string; run: () => void } } | null {
    let seen = 0;
    try {
      seen = Number(this.seen?.getItem(APPENDED_SEEN_KEY) ?? 0) || 0;
    } catch {
      // Unreadable storage: show it this time.
    }
    const fresh = view.appended.filter((a) => a.revision > seen);
    if (fresh.length === 0) return null;
    try {
      this.seen?.setItem(APPENDED_SEEN_KEY, String(Math.max(...fresh.map((a) => a.revision))));
    } catch {
      // Shown anyway.
    }
    const message = fresh
      .map((a) => i18n.t(a.workRoles.length === 1 ? "roles.appendedOne" : "roles.appendedMany", { account: a.account, count: a.workRoles.length }))
      .join(" ");
    return { level: "info", message, action: { label: i18n.t("roles.openRoles"), run: () => this.ui.showSettings("ai-accounts", ROLES_PAGE) } };
  }

  /**
   * Resolves `true` when the run may start: every role has a ranking, or the person accepted
   * the suggested order. `false` when they chose to set it up themselves or closed the
   * question. When the roles cannot be read, the question says so and the run does not start
   * (Tamma refuses unranked work anyway).
   */
  async ensure(projectId?: string): Promise<boolean> {
    let view: RolesView | null = null;
    let error: string | null = null;
    try {
      view = parseRolesView(await this.daemon.call({ op: "roles_get", ...(projectId ? { project_id: projectId } : {}) }));
    } catch (cause) {
      error = i18n.t("roles.loadFailed", { reason: toTransportError(cause).message });
    }
    if (view && !view.needsRanking) return true;
    return this.ask(view, error);
  }

  /**
   * Turns a refused start into the question. Returns `true` when the cause was a missing
   * ranking (the question is now open), `false` for any other failure.
   */
  handle(cause: unknown, projectId?: string): boolean {
    if (!needsRanking(cause)) return false;
    void this.ensure(projectId);
    return true;
  }

  private ask(view: RolesView | null, error: string | null): Promise<boolean> {
    this.resolve?.(false);
    this.view = view;
    this.error = error;
    this.open = true;
    return new Promise<boolean>((resolve) => (this.resolve = resolve));
  }

  /** Saves the suggested order for every role without one, then lets the run start. */
  async useSuggested(): Promise<void> {
    const view = this.view;
    if (!view || this.busy) return;
    const roles = suggestedRankings(view);
    if (roles.length === 0) {
      this.chooseInSettings();
      return;
    }
    this.busy = true;
    this.error = null;
    try {
      await this.daemon.call({ op: "roles_set", roles, expected_revision: view.revision });
      this.finish(true);
    } catch (cause) {
      this.error = cause instanceof Error ? cause.message : String(cause);
    } finally {
      this.busy = false;
    }
  }

  /** Opens Settings → AI accounts → Roles; the run waits for the person to start it again. */
  chooseInSettings(): void {
    this.ui.showSettings("ai-accounts", ROLES_PAGE);
    this.finish(false);
  }

  dismiss(): void {
    this.finish(false);
  }

  private finish(go: boolean): void {
    this.open = false;
    const resolve = this.resolve;
    this.resolve = null;
    resolve?.(go);
  }
}
