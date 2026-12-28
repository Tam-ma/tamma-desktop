/**
 * The Overview's status, per project, as the `status-answer` flow last answered it
 * (tammad `workflow.status_answer`). Asked when the Overview opens with no answer or a stale
 * one, again when the project's own records change, and again after a failed ask once its
 * back-off ends; never on a timer while the last answer is good.
 */
import { toTransportError } from "../ipc/transport";
import type { DaemonOp } from "../ipc/daemon-ops";
import { decodeStatusAnswer, type StatusAnswer } from "./status-answer";

/** An answer older than this is asked again when the Overview opens. */
export const STATUS_STALE_AFTER_MS = 5 * 60_000;
/** Re-asks this long after the project's records stop changing (a run streams many events). */
export const STATUS_RECHECK_DELAY_MS = 1500;
/** After a failed ask, the next one waits at least this long, doubling with each failure in a row. */
export const STATUS_BACKOFF_MS = 10_000;
export const STATUS_BACKOFF_MAX_MS = 5 * 60_000;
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
  /** The project records the last ask (good or failed) was for. */
  asked: string | null;
  /** Failed asks in a row; reset by a good answer. */
  failures: number;
  /** No automatic ask before this time (this computer's clock), after failures. */
  retryAt: number | null;
}

type Call = (op: DaemonOp) => Promise<unknown>;

export class StatusAnswerStore {
  byProject = $state<Record<string, ProjectStatusAnswer>>({});
  private seq = new Map<string, number>();
  private ownRuns = new Map<string, Set<string>>();

  get(projectId: string | null | undefined): ProjectStatusAnswer | null {
    return projectId ? (this.byProject[projectId] ?? null) : null;
  }

  /** Workflow ids of `status-answer` runs this store itself started for `projectId`. */
  ownRunIds(projectId: string | null | undefined): ReadonlySet<string> | undefined {
    return projectId ? this.ownRuns.get(projectId) : undefined;
  }

  private recordOwnRun(projectId: string, workflowId: string | null | undefined): void {
    if (!workflowId) return;
    let ids = this.ownRuns.get(projectId);
    if (!ids) {
      ids = new Set();
      this.ownRuns.set(projectId, ids);
    }
    ids.add(workflowId);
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
    const kept = {
      answer: prev?.answer ?? null,
      receivedAt: prev?.receivedAt ?? null,
      failures: prev?.failures ?? 0,
      retryAt: prev?.retryAt ?? null,
    };
    this.byProject[projectId] = { ...kept, loading: true, error: null, asked: fingerprint };
    let error: StatusAnswerError;
    try {
      const answer = decodeStatusAnswer(await call({ op: "workflow_status_answer", project_id: projectId }));
      if (answer?.workflowId) this.recordOwnRun(projectId, answer.workflowId);
      if (this.seq.get(projectId) !== seq) return;
      if (answer && answer.status === "completed") {
        this.byProject[projectId] = {
          answer,
          receivedAt: clock(),
          loading: false,
          error: null,
          asked: fingerprint,
          failures: 0,
          retryAt: null,
        };
        return;
      }
      error = answer ? { kind: "incomplete", workflowId: answer.workflowId } : { kind: "invalid" };
    } catch (e) {
      if (this.seq.get(projectId) !== seq) return;
      const te = toTransportError(e);
      if (te.code === STATUS_INCOMPLETE_CODE) {
        const id = te.details?.["workflow_id"];
        error = { kind: "incomplete", workflowId: typeof id === "string" && id ? id : null };
      } else {
        error = { kind: "failed", message: te.message };
      }
    }
    const failures = kept.failures + 1;
    const backoff = Math.min(STATUS_BACKOFF_MS * 2 ** (failures - 1), STATUS_BACKOFF_MAX_MS);
    this.byProject[projectId] = { ...kept, loading: false, error, asked: fingerprint, failures, retryAt: clock() + backoff };
  }

  /**
   * How long to wait before asking about these records on its own, or null not to ask.
   * Never while an ask is out: its settling plans again, so changes made meanwhile are kept.
   * Changed records wait for the debounce, and after failures for the back-off too. Unchanged
   * ones are asked again when the last ask failed or the answer went stale, once the back-off
   * (a floor, not a stop) has passed; the caller arms a timer for that wait.
   */
  nextAsk(projectId: string, fingerprint: string, now: number = Date.now()): number | null {
    const cur = this.byProject[projectId];
    if (!cur) return 0;
    if (cur.loading) return null;
    const wait = Math.max(0, (cur.retryAt ?? 0) - now);
    if (fingerprint !== cur.asked) return Math.max(STATUS_RECHECK_DELAY_MS, wait);
    if (cur.failures > 0 || this.isStale(projectId, now)) return wait;
    return null;
  }

  reset(): void {
    this.byProject = {};
    this.seq.clear();
    this.ownRuns.clear();
  }
}

export const statusAnswers = new StatusAnswerStore();
