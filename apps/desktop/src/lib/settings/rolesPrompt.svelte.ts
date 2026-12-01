/**
 * The first-run question: when some kind of work has no ranked accounts yet, starting a run
 * asks the person to choose (or accept the suggested order) instead of silently sending
 * everything to one account.
 */
import { i18n } from "../i18n/i18n.svelte";
import type { DaemonOp } from "../ipc/daemon-ops";
import { toTransportError } from "../ipc/transport";
import { parseRolesView, suggestedRankings, type RolesView } from "./roles";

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
  showSettings(section: "providers", page?: string): void;
}

/** The Settings page id of Providers → Roles. */
export const ROLES_PAGE = "work-roles";

export class RolesPrompt {
  open = $state(false);
  view = $state<RolesView | null>(null);
  busy = $state(false);
  error = $state<string | null>(null);
  private resolve: ((go: boolean) => void) | null = null;

  constructor(
    private readonly daemon: Caller,
    private readonly ui: Navigator,
  ) {}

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

  /** Opens Settings → Providers → Roles; the run waits for the person to start it again. */
  chooseInSettings(): void {
    this.ui.showSettings("providers", ROLES_PAGE);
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
