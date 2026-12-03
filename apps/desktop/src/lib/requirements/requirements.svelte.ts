/**
 * The requirements stage before planning: every work request (chat, a new issue, a connector
 * item) gathers its requirements first. Tamma asks plain questions in the thread, folds the
 * answers in and writes a requirements document for the person to approve.
 *
 * This store reads the ongoing runs across projects (the sidebar list), one run's questions,
 * answers and document (the thread card), and sends the person's answers, routing choices
 * and cancels. Payloads from tammad are untrusted, so every reader is defensive. Nothing
 * here is stored in the browser: tammad keeps the runs, and they survive a restart there.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull, type DaemonOp } from "../ipc/daemon-ops";
import { toTransportError } from "../ipc/transport";
import { daemon } from "../stores/daemon.svelte";

/** Longest answer, note or change (characters), as tammad accepts. */
export const MAX_REQUIREMENTS_ANSWER = 8000;

const ID_RE = /^[A-Za-z0-9._:-]{1,128}$/;

export type RequirementsStage = "assess" | "ask" | "incorporate" | "write" | "approve";
const STAGES = new Set<string>(["assess", "ask", "incorporate", "write", "approve"]);

export interface RequirementsQuestion {
  id: string;
  text: string;
  options: string[];
}

export interface RequirementsWait {
  waitId: string;
  stageId: string;
  /** `question` (the questions) or `plan_decision` (approve the document). */
  kind: "question" | "plan_decision";
  question: string;
  options: { id: string; label: string }[];
  questions: RequirementsQuestion[];
  expiresAtMs: number | null;
}

export interface RequirementsRun {
  runId: string;
  projectId: string;
  threadId: string;
  /** `active`, `completed`, `escalated`, `halted` or `cancelled`. */
  status: string;
  stage: RequirementsStage;
  round: number;
  maxRounds: number;
  waitingForYou: boolean;
  wait: RequirementsWait | null;
  title: string | null;
  origin: string;
  lastError: string | null;
  startedAtMs: number;
  updatedAtMs: number;
}

export interface HeldMessage {
  messageId: string;
  text: string;
}

export interface RequirementsDetail extends RequirementsRun {
  /** Every question asked, in this computer's wording. */
  questions: RequirementsQuestion[];
  answers: { round: number; answers: { questionId: string; answer: string }[]; note: string | null }[];
  document: string | null;
  assumptionReason: string | null;
  heldMessages: HeldMessage[];
}

function normalizeWait(v: unknown): RequirementsWait | null {
  const o = obj(v);
  const waitId = s(o["wait_id"]);
  if (!ID_RE.test(waitId)) return null;
  return {
    waitId,
    stageId: s(o["stage_id"]),
    kind: s(o["kind"]) === "plan_decision" ? "plan_decision" : "question",
    question: s(o["question"]).slice(0, 1000),
    options: arr(o["options"])
      .map((x) => ({ id: s(obj(x)["id"]), label: s(obj(x)["label"]).slice(0, 128) }))
      .filter((x) => ID_RE.test(x.id))
      .slice(0, 8),
    questions: normalizeQuestions(o["questions"]),
    expiresAtMs: nOrNull(o["expires_at_ms"]),
  };
}

function normalizeQuestions(v: unknown): RequirementsQuestion[] {
  return arr(v)
    .map((x) => {
      const q = obj(x);
      return {
        id: s(q["id"]),
        text: s(q["text"]).slice(0, 1000),
        options: arr(q["options"]).map((o) => s(o).slice(0, 256)).filter((o) => o.length > 0).slice(0, 8),
      };
    })
    .filter((q) => ID_RE.test(q.id) && q.text.length > 0)
    .slice(0, 8);
}

export function normalizeRun(v: unknown): RequirementsRun | null {
  const o = obj(v);
  const runId = s(o["run_id"]);
  const projectId = s(o["project_id"]);
  if (!ID_RE.test(runId) || !projectId) return null;
  const stage = s(o["stage"]);
  const title = sOrNull(o["title"]);
  return {
    runId,
    projectId,
    threadId: s(o["thread_id"]),
    status: s(o["status"], "active"),
    stage: (STAGES.has(stage) ? stage : "assess") as RequirementsStage,
    round: n(o["round"]),
    maxRounds: n(o["max_rounds"], 3),
    waitingForYou: b(o["waiting_for_you"]),
    wait: o["wait"] ? normalizeWait(o["wait"]) : null,
    title: title ? title.slice(0, 200) : null,
    origin: s(o["origin"], "chat"),
    lastError: sOrNull(o["last_error"]),
    startedAtMs: n(o["started_at_ms"]),
    updatedAtMs: n(o["updated_at_ms"]),
  };
}

export function normalizeRuns(v: unknown): RequirementsRun[] {
  return arr(obj(v)["runs"]).flatMap((r) => {
    const run = normalizeRun(r);
    return run ? [run] : [];
  });
}

export function normalizeDetail(v: unknown): RequirementsDetail | null {
  const run = normalizeRun(v);
  if (!run) return null;
  const o = obj(v);
  return {
    ...run,
    questions: normalizeQuestions(o["questions"]),
    answers: arr(o["answers"]).map((r) => {
      const round = obj(r);
      return {
        round: n(round["round"]),
        answers: arr(round["answers"]).map((a) => ({ questionId: s(obj(a)["question_id"]), answer: s(obj(a)["answer"]) })),
        note: sOrNull(round["note"]),
      };
    }),
    document: sOrNull(o["document"]),
    assumptionReason: sOrNull(o["assumption_reason"]),
    heldMessages: arr(o["held_messages"])
      .map((m) => ({ messageId: s(obj(m)["message_id"]), text: s(obj(m)["text"]).slice(0, MAX_REQUIREMENTS_ANSWER) }))
      .filter((m) => ID_RE.test(m.messageId)),
  };
}

export type RespondChoice = "answer" | "proceed" | "escalate" | "approve" | "change";

class RequirementsStore {
  /** Open runs across every project (the sidebar list). */
  runs = $state<RequirementsRun[]>([]);
  /** Loaded details by run id (the thread card). */
  details = $state<Record<string, RequirementsDetail>>({});
  /** The last refusal, in plain words. */
  error = $state<string | null>(null);
  private resumed = new Set<string>();

  private async call(op: DaemonOp): Promise<unknown> {
    return daemon.request("daemon_call", { op });
  }

  /** The open run of a project's thread, if any. */
  forProject(projectId: string | null): RequirementsRun | null {
    if (!projectId) return null;
    return this.runs.find((r) => r.projectId === projectId && r.threadId === `orc:${projectId}`) ?? null;
  }

  /** Reloads the open runs and the details already shown. */
  async refresh(): Promise<void> {
    try {
      this.runs = normalizeRuns(await this.call({ op: "requirements_list", open_only: true }));
    } catch {
      return;
    }
    const shown = new Set([...Object.keys(this.details), ...this.runs.map((r) => r.runId)]);
    await Promise.all([...shown].map((id) => this.load(id)));
  }

  /** Loads one run's questions, answers and document. */
  async load(runId: string): Promise<RequirementsDetail | null> {
    try {
      const detail = normalizeDetail(await this.call({ op: "requirements_get", run_id: runId }));
      if (detail) this.details = { ...this.details, [runId]: detail };
      return detail;
    } catch {
      return null;
    }
  }

  /**
   * Picks open runs up where they stopped (at startup, and once per thread when it opens):
   * tammad reconciles with Tamma AI and keeps waiting at the same step. Never restarts a run.
   */
  async resume(projectId?: string): Promise<void> {
    const key = projectId ?? "*";
    if (this.resumed.has(key)) return;
    this.resumed.add(key);
    try {
      const op: DaemonOp = projectId
        ? { op: "requirements_resume", project_id: projectId, thread_id: `orc:${projectId}` }
        : { op: "requirements_resume" };
      await this.call(op);
    } catch {
      this.resumed.delete(key);
    }
    await this.refresh();
  }

  /** On every (re)connection to tammad: threads resume again, then every open run is picked up. */
  async connected(): Promise<void> {
    this.resumed.clear();
    await this.resume();
  }

  /** Sends the person's answer. Returns whether tammad took it. */
  async respond(
    run: RequirementsRun,
    choice: RespondChoice,
    input: { answers?: { questionId: string; answer: string }[]; note?: string; change?: string } = {},
  ): Promise<boolean> {
    const wait = run.wait;
    if (!wait) return false;
    const answers = (input.answers ?? [])
      .map((a) => ({ question_id: a.questionId, answer: a.answer.trim().slice(0, MAX_REQUIREMENTS_ANSWER) }))
      .filter((a) => a.answer.length > 0);
    const note = input.note?.trim().slice(0, MAX_REQUIREMENTS_ANSWER);
    const change = input.change?.trim().slice(0, MAX_REQUIREMENTS_ANSWER);
    try {
      await this.call({
        op: "requirements_respond",
        run_id: run.runId,
        wait_id: wait.waitId,
        choice,
        ...(answers.length ? { answers } : {}),
        ...(note ? { note } : {}),
        ...(change ? { change } : {}),
        command_id: crypto.randomUUID(),
      });
      this.error = null;
      await this.refresh();
      return true;
    } catch (e) {
      this.error = toTransportError(e).message;
      return false;
    }
  }

  /** Says where a held chat message goes: the open questions, or a new request. */
  async route(runId: string, messageId: string, route: "answer" | "new_request"): Promise<boolean> {
    try {
      await this.call({ op: "requirements_route", run_id: runId, message_id: messageId, route });
      this.error = null;
      await this.refresh();
      return true;
    } catch (e) {
      this.error = toTransportError(e).message;
      return false;
    }
  }

  /** Ends the run and its work, cleanly. */
  async cancel(runId: string): Promise<boolean> {
    try {
      await this.call({ op: "requirements_cancel", run_id: runId });
      this.error = null;
      await this.refresh();
      return true;
    } catch (e) {
      this.error = toTransportError(e).message;
      return false;
    }
  }

  /** Test helper: forget everything. */
  reset(): void {
    this.runs = [];
    this.details = {};
    this.error = null;
    this.resumed.clear();
  }
}

export const requirements = new RequirementsStore();
