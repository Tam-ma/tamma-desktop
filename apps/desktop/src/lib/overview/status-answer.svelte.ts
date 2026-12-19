/**
 * The Overview's status, per project, as the `status-answer` flow last answered it
 * (tammad `workflow.status_answer`). Asked when the Overview opens with no answer or a stale
 * one, and again when the project's own records change; never on a timer.
 */
import { toTransportError } from "../ipc/transport";
import type { DaemonOp } from "../ipc/daemon-ops";
import { decodeStatusAnswer, type StatusAnswer } from "./status-answer";

/** An answer older than this is asked again when the Overview opens. */
export const STATUS_STALE_AFTER_MS = 5 * 60_000;
/** tammad's code for a status check whose run did not finish. */
export const STATUS_INCOMPLETE_CODE = "STATUS_ANSWER.INCOMPLETE";

export type StatusAnswerError =
  /** The run did not finish: its answer would be empty, not "nothing recorded". */
  | { kind: "incomplete"; workflowId: string | null }
  /** tammad answered something that is not a status-answer result. */
  | { kind: "invalid" }
  | { kind: "failed"; message: string };

export interface ProjectStatusAnswer {
  /** The last good answer; kept when a later ask fails. */
  answer: StatusAnswer | null;
  /** When that answer arrived here (this computer's clock). */
  receivedAt: number | null;
  loading: boolean;
  error: StatusAnswerError | null;
  /** The project records the last good answer is for; null after a failed ask, so it is retried. */
  fingerprint: string | null;
}

type Call = (op: DaemonOp) => Promise<unknown>;

export class StatusAnswerStore {
  byProject = $state<Record<string, ProjectStatusAnswer>>({});
  private seq = new Map<string, number>();

  get(projectId: string | null | undefined): ProjectStatusAnswer | null {
    return projectId ? (this.byProject[projectId] ?? null) : null;
  }

  /** Whether the project has no good answer, or one older than `STATUS_STALE_AFTER_MS`. */
  isStale(projectId: string, now: number = Date.now()): boolean {
    const at = this.byProject[projectId]?.receivedAt;
    return at == null || now - at >= STATUS_STALE_AFTER_MS;
  }

  /** Asks again; a newer ask for the same project wins over an older one still in flight. */
  async refresh(projectId: string, call: Call, fingerprint: string | null = null, now: number | (() => number) = Date.now): Promise<void> {
    const clock = typeof now === "number" ? () => now : now;
    const seq = (this.seq.get(projectId) ?? 0) + 1;
    this.seq.set(projectId, seq);
    const prev = this.byProject[projectId];
    const kept = { answer: prev?.answer ?? null, receivedAt: prev?.receivedAt ?? null };
    this.byProject[projectId] = { ...kept, loading: true, error: null, fingerprint: prev?.fingerprint ?? null };
    let error: StatusAnswerError;
    try {
      const answer = decodeStatusAnswer(await call({ op: "workflow_status_answer", project_id: projectId }));
      if (this.seq.get(projectId) !== seq) return;
      if (answer && answer.status === "completed") {
        this.byProject[projectId] = { answer, receivedAt: clock(), loading: false, error: null, fingerprint };
        return;
      }
      error = answer ? { kind: "incomplete", workflowId: answer.workflowId } : { kind: "invalid" };
    } catch (e) {
      if (this.seq.get(projectId) !== seq) return;
      const te = toTransportError(e);
      error = te.code === STATUS_INCOMPLETE_CODE ? { kind: "incomplete", workflowId: null } : { kind: "failed", message: te.message };
    }
    this.byProject[projectId] = { ...kept, loading: false, error, fingerprint: null };
  }

  /** Asks only when the project's records changed since the last good answer (or there is none). */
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
