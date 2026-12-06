/**
 * A start proposal waiting for "Approve and start", shared by every place that shows it (the
 * chat thread and the Decisions pane): approving or dismissing it in one place updates both.
 */
import { i18n } from "../i18n/i18n.svelte";
import { obj, s } from "../ipc/daemon-ops";
import { startFailureMessage } from "../ipc/transport";
import { daemon } from "./daemon.svelte";
import { formatStartProposalDetails, startProposalCommands } from "./projection";
import { rolesPrompt } from "./rolesPrompt.svelte";

export interface StartProposalView {
  status: "loading" | "loaded" | "error";
  /** The daemon's state for it: `recorded` while it waits on the person. */
  state: string | null;
  details: string[] | null;
  /** The test and lint commands it shows, as the person would type them. */
  test: string | null;
  lint: string | null;
  loadError: string;
  /** An approve or dismiss is being sent. */
  busy: boolean;
  /** Why the last approve or dismiss did not go through. */
  actionError: string;
}

const keyOf = (projectId: string, proposalId: string) => `${projectId}/${proposalId}`;

class StartProposals {
  views = $state<Record<string, StartProposalView>>({});
  #seq = new Map<string, number>();

  view(projectId: string, proposalId: string): StartProposalView | undefined {
    return this.views[keyOf(projectId, proposalId)];
  }

  /** Whether it can be approved or dismissed now. */
  waiting(projectId: string, proposalId: string): boolean {
    const v = this.view(projectId, proposalId);
    return Boolean(v && !v.busy && v.status === "loaded" && v.state === "recorded");
  }

  #patch(key: string, patch: Partial<StartProposalView>): void {
    const v = this.views[key];
    if (v) Object.assign(v, patch);
  }

  /**
   * Reads the proposal from the daemon (its details are local only, never in events). Only
   * the newest read for it counts.
   */
  load(projectId: string, proposalId: string): void {
    const key = keyOf(projectId, proposalId);
    const seq = (this.#seq.get(key) ?? 0) + 1;
    this.#seq.set(key, seq);
    const prev = this.views[key];
    this.views[key] = {
      status: "loading", state: null, details: null, test: null, lint: null, loadError: "",
      busy: prev?.busy ?? false, actionError: prev?.actionError ?? "",
    };
    const current = () => this.#seq.get(key) === seq;
    void daemon.call({ op: "orc_start_proposal", project_id: projectId, proposal_id: proposalId }).then(
      (raw) => {
        if (!current()) return;
        const p = obj(raw);
        const state = s(p["state"]);
        if (s(p["proposal_id"]) !== proposalId || s(p["project_id"]) !== projectId || !state) {
          this.#patch(key, { status: "error", loadError: i18n.t("chat.start.loadFailed") });
          return;
        }
        const details = formatStartProposalDetails(raw);
        this.#patch(key, { status: "loaded", state, details: details.length ? details : null, ...startProposalCommands(raw) });
        const repoPath = s(p["repo_path"]);
        if (repoPath) {
          const project = daemon.state.projects.find((proj) => proj.id === projectId);
          if (project && !project.repoPath) project.repoPath = repoPath;
        }
      },
      (cause: unknown) => {
        if (current()) this.#patch(key, { status: "error", loadError: startFailureMessage(cause, i18n.t("chat.start.loadFailed")) });
      },
    );
  }

  /**
   * "Approve and start". Approving confirms the test and lint commands it shows for the
   * project; `edits` are the ones the person changed (an empty lint command declines it). On
   * failure it reads the proposal again: it waits again, or was replaced.
   */
  async approve(projectId: string, proposalId: string, edits: { test?: string; lint?: string } = {}): Promise<void> {
    if (!this.waiting(projectId, proposalId)) return;
    const key = keyOf(projectId, proposalId);
    this.#patch(key, { busy: true, actionError: "" });
    try {
      // The first run asks who does each kind of work instead of silently using one account.
      if (!(await rolesPrompt.ensure(projectId))) return;
      const view = this.views[key];
      const test = edits.test !== undefined && view?.test && edits.test.trim() !== view.test ? { test_command: edits.test } : {};
      const lint = edits.lint !== undefined && view?.lint && edits.lint.trim() !== view.lint ? { lint_command: edits.lint } : {};
      await daemon.call({ op: "orc_approve_start", project_id: projectId, proposal_id: proposalId, ...test, ...lint });
      this.#patch(key, { state: "approved" });
    } catch (cause) {
      if (!rolesPrompt.handle(cause, projectId)) {
        this.#patch(key, { actionError: startFailureMessage(cause, i18n.t("chat.start.approveFailed")) });
      }
      this.load(projectId, proposalId);
    } finally {
      this.#patch(key, { busy: false });
    }
  }

  /** "Dismiss": the work does not start from it, and Tamma is told. */
  async dismiss(projectId: string, proposalId: string): Promise<void> {
    if (!this.waiting(projectId, proposalId)) return;
    const key = keyOf(projectId, proposalId);
    this.#patch(key, { busy: true, actionError: "" });
    try {
      await daemon.call({ op: "orc_dismiss_start", project_id: projectId, proposal_id: proposalId });
      this.#patch(key, { state: "dismissed" });
    } catch (cause) {
      this.#patch(key, { actionError: startFailureMessage(cause, i18n.t("chat.start.dismissFailed")) });
      this.load(projectId, proposalId);
    } finally {
      this.#patch(key, { busy: false });
    }
  }
}

export const startProposals = new StartProposals();
