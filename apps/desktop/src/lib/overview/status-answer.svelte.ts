/**
 * The Overview's status, per project, as the `status-answer` flow last answered it
 * (tammad `workflow.status_answer`). Asked when the Overview opens and again when the
 * project's own records change (a run moved, a decision landed); never on a timer.
 */
import { toTransportError } from "../ipc/transport";
import type { DaemonOp } from "../ipc/daemon-ops";
import { decodeStatusAnswer, type StatusAnswer } from "./status-answer";

export interface ProjectStatusAnswer {
  answer: StatusAnswer | null;
  loading: boolean;
  error: string | null;
  /** The project records the last ask was for (see `overviewStatusFingerprint`). */
  fingerprint: string | null;
}

type Call = (op: DaemonOp) => Promise<unknown>;

export class StatusAnswerStore {
  byProject = $state<Record<string, ProjectStatusAnswer>>({});
  private seq = new Map<string, number>();

  get(projectId: string | null | undefined): ProjectStatusAnswer | null {
    return projectId ? (this.byProject[projectId] ?? null) : null;
  }

  /** Asks again; a newer ask for the same project wins over an older one still in flight. */
  async refresh(projectId: string, call: Call, fingerprint: string | null = null): Promise<void> {
    const seq = (this.seq.get(projectId) ?? 0) + 1;
    this.seq.set(projectId, seq);
    const prev = this.byProject[projectId];
    this.byProject[projectId] = { answer: prev?.answer ?? null, loading: true, error: null, fingerprint };
    try {
      const answer = decodeStatusAnswer(await call({ op: "workflow_status_answer", project_id: projectId }));
      if (this.seq.get(projectId) !== seq) return;
      this.byProject[projectId] = answer
        ? { answer, loading: false, error: null, fingerprint }
        : { answer: prev?.answer ?? null, loading: false, error: "invalid", fingerprint };
    } catch (e) {
      if (this.seq.get(projectId) !== seq) return;
      this.byProject[projectId] = { answer: prev?.answer ?? null, loading: false, error: toTransportError(e).message, fingerprint };
    }
  }

  /** Asks only when the project's records changed since the last ask (or nothing was asked yet). */
  refreshIfChanged(projectId: string, fingerprint: string, call: Call): Promise<void> | null {
    const cur = this.byProject[projectId];
    if (cur && cur.fingerprint === fingerprint) return null;
    return this.refresh(projectId, call, fingerprint);
  }

  reset(): void {
    this.byProject = {};
    this.seq.clear();
  }
}

export const statusAnswers = new StatusAnswerStore();
