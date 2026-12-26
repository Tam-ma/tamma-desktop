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
import type { MessageKey } from "../i18n/catalog.en";
import { daemon } from "../stores/daemon.svelte";

/** Longest answer, note or change (characters), as tammad accepts. */
export const MAX_REQUIREMENTS_ANSWER = 8000;

const ID_RE = /^[A-Za-z0-9._:-]{1,128}$/;

/** Keeps the first item per key (ids and suggestions arrive from a model; repeats would break keyed lists). */
function uniqueBy<T>(items: T[], key: (item: T) => string): T[] {
  const seen = new Set<string>();
  return items.filter((item) => {
    const k = key(item);
    if (seen.has(k)) return false;
    seen.add(k);
    return true;
  });
}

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
  workWorkflowId: string | null;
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
  lastErrorCode: string | null;
  /** Chat messages held for the person to route; an ended run stays listed while any remain. */
  heldCount: number;
  startedAtMs: number;
  updatedAtMs: number;
}

export interface HeldMessage {
  messageId: string;
  text: string;
  /** It may reply to what Tamma asked in chat, and that question is still open. */
  tammaAsked: boolean;
}

/** A choice Tamma made on the person's behalf: never the person's answer. */
export interface RequirementsAssumption {
  /** The question or rule it is about; empty for a change at approval. */
  about: string;
  chose: string;
  /** `false` when it changes existing behaviour; `null` when Tamma did not say. */
  keepsExisting: boolean | null;
  changes: string | null;
  why: string | null;
  /** `assumptions`, `document`, `note`, `change` or `unreadable` (a kept list that could not be read). */
  from: string;
}

export interface RequirementsDetail extends RequirementsRun {
  /** Every question asked, in this computer's wording. */
  questions: RequirementsQuestion[];
  /** `byPerson` is false for a round Tamma gave on the person's behalf. */
  answers: { round: number; answers: { questionId: string; answer: string }[]; note: string | null; byPerson: boolean }[];
  document: string | null;
  assumptionReason: string | null;
  /** Tamma's assumptions, listed apart from the person's answers: every one that holds the
   *  approval for the person, then those that keep existing behaviour, up to the list's size. */
  assumptions: RequirementsAssumption[];
  /** How many that keep existing behaviour are not listed. */
  assumptionsNotShown: number;
  heldMessages: HeldMessage[];
}

/** How many assumptions that keep existing behaviour the card lists. */
const SHOWN_ASSUMPTIONS = 64;

/** Every assumption that holds the approval for the person (it may change existing behaviour,
 *  or says nothing either way, or the list was unreadable) is listed, never cut; those that
 *  keep existing behaviour fill the list up to its size, in order, and the rest are counted. */
function shownAssumptions(all: RequirementsAssumption[]): { shown: RequirementsAssumption[]; notShown: number } {
  let room = SHOWN_ASSUMPTIONS - all.filter((a) => a.keepsExisting !== true).length;
  const shown = all.filter((a) => a.keepsExisting !== true || room-- > 0);
  return { shown, notShown: all.length - shown.length };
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
    options: uniqueBy(
      arr(o["options"])
        .map((x) => ({ id: s(obj(x)["id"]), label: s(obj(x)["label"]).slice(0, 128) }))
        .filter((x) => ID_RE.test(x.id)),
      (x) => x.id,
    ).slice(0, 8),
    questions: normalizeQuestions(o["questions"]),
    expiresAtMs: (() => {
      const rawExpires = nOrNull(o["expires_at_ms"]);
      return rawExpires !== null && rawExpires > 0 ? rawExpires : null;
    })(),
  };
}

function normalizeQuestions(v: unknown): RequirementsQuestion[] {
  const questions = arr(v)
    .map((x) => {
      const q = obj(x);
      const options = arr(q["options"])
        .map((o) => s(o).trim().slice(0, 256))
        .filter((o) => o.length > 0);
      return { id: s(q["id"]), text: s(q["text"]).slice(0, 1000), options: uniqueBy(options, (o) => o).slice(0, 8) };
    })
    .filter((q) => ID_RE.test(q.id) && q.text.length > 0);
  return uniqueBy(questions, (q) => q.id).slice(0, 8);
}

export function normalizeRun(v: unknown): RequirementsRun | null {
  const o = obj(v);
  const runId = s(o["run_id"]);
  const projectId = s(o["project_id"]);
  if (!ID_RE.test(runId) || !projectId) return null;
  const stage = s(o["stage"]);
  const title = sOrNull(o["title"]);
  const work = sOrNull(o["work_workflow_id"]);
  const errorCode = sOrNull(o["last_error_code"]);
  return {
    runId,
    projectId,
    threadId: s(o["thread_id"]),
    workWorkflowId: work && ID_RE.test(work) ? work : null,
    status: s(o["status"], "active"),
    stage: (STAGES.has(stage) ? stage : "assess") as RequirementsStage,
    round: n(o["round"]),
    maxRounds: n(o["max_rounds"], 3),
    waitingForYou: b(o["waiting_for_you"]),
    wait: o["wait"] ? normalizeWait(o["wait"]) : null,
    title: title ? title.slice(0, 200) : null,
    origin: s(o["origin"], "chat"),
    lastError: sOrNull(o["last_error"]),
    lastErrorCode: errorCode && ID_RE.test(errorCode) ? errorCode : null,
    heldCount: n(o["held_count"]),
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
  const assumptions = shownAssumptions(
    arr(o["assumptions"])
      .map((x) => {
        const a = obj(x);
        const keeps = a["keeps_existing"];
        return {
          about: s(a["about"]).slice(0, 2000),
          chose: s(a["chose"]).slice(0, 2000),
          keepsExisting: typeof keeps === "boolean" ? keeps : null,
          changes: sOrNull(a["changes"]),
          why: sOrNull(a["why"]),
          from: s(a["from"]),
        };
      })
      // Only an empty one that keeps existing behaviour is left out: one that holds the approval
      // (and an unreadable kept list, which has no text) is always listed, so the person sees it.
      .filter((a) => a.chose.trim().length > 0 || a.keepsExisting !== true || a.from === "unreadable"),
  );
  return {
    ...run,
    questions: normalizeQuestions(o["questions"]),
    answers: arr(o["answers"]).map((r) => {
      const round = obj(r);
      return {
        round: n(round["round"]),
        answers: arr(round["answers"]).map((a) => ({ questionId: s(obj(a)["question_id"]), answer: s(obj(a)["answer"]) })),
        note: sOrNull(round["note"]),
        byPerson: round["by"] === "person",
      };
    }),
    document: sOrNull(o["document"]),
    assumptionReason: sOrNull(o["assumption_reason"]),
    assumptions: assumptions.shown,
    assumptionsNotShown: assumptions.notShown,
    heldMessages: uniqueBy(
      arr(o["held_messages"])
        .map((m) => ({
          messageId: s(obj(m)["message_id"]),
          text: s(obj(m)["text"]).slice(0, MAX_REQUIREMENTS_ANSWER),
          tammaAsked: obj(m)["tamma_asked"] === true,
        }))
        .filter((m) => ID_RE.test(m.messageId)),
      (m) => m.messageId,
    ),
  };
}

/** Where a held chat message goes. */
export type HeldRoute = "answer" | "new_request" | "dismiss";

export type RespondChoice = "answer" | "proceed" | "escalate" | "approve" | "change";

/** A refusal in plain words: tammad's own wording (or a validation message) is never shown. */
export type RequirementsError = Extract<MessageKey, `requirements.error.${string}`>;

/** Codes that mean the request may never have reached Tamma, or Tamma is not running. */
const UNREACHABLE = new Set([
  "DAEMON.CLOSED",
  "DAEMON.TIMEOUT",
  "DAEMON.IO",
  "DAEMON.NOT_CONNECTED",
  "DAEMON.EXITING",
  "DAEMON.RESTART_FAILED",
  "DAEMON.BAD_ENDPOINT",
]);

function refusal(e: unknown): RequirementsError {
  const { code } = toTransportError(e);
  if (code === "DAEMON.CONFLICT") return "requirements.error.moved";
  // A held message already routed or dismissed (another window, an earlier click).
  if (code === "WORKFLOW.HELD_MESSAGE_GONE") return "requirements.error.handled";
  if (UNREACHABLE.has(code)) return "requirements.error.unreachable";
  return "requirements.error.failed";
}

class RequirementsStore {
  /** Open runs across every project (the sidebar list). */
  runs = $state<RequirementsRun[]>([]);
  /** Loaded details by run id (the thread card). */
  details = $state<Record<string, RequirementsDetail>>({});
  /** The last refusal, as a message to show in the person's language. */
  error = $state<RequirementsError | null>(null);
  /** The run the person opened from the sidebar (its card is brought into view). */
  focusRun = $state<string | null>(null);
  /** The tammad instance runs were last resumed on; empty until connected. */
  instance = $state("");
  private resumed = new Set<string>();
  /** Newest list and detail reads: an older answer never overwrites a newer one. */
  private listSeq = 0;
  private detailSeq = new Map<string, number>();

  private async call(op: DaemonOp): Promise<unknown> {
    return daemon.request("daemon_call", { op });
  }

  /**
   * Whether `r` belongs to `projectId`'s main thread: legacy `orc:<project>` runs, or flow
   * sub-thread runs (`wf-...` / its `workWorkflowId`), mirroring Rust's `narrates_to_project`.
   */
  private belongsToProjectThread(r: RequirementsRun, projectId: string): boolean {
    return (
      r.threadId === `orc:${projectId}` ||
      (r.workWorkflowId !== null && r.threadId === r.workWorkflowId) ||
      r.threadId.startsWith("wf-")
    );
  }

  /** The runs a project's thread shows: open ones, and ended ones still holding a message. */
  inProject(projectId: string | null): RequirementsRun[] {
    if (!projectId) return [];
    return this.runs.filter(
      (r) =>
        r.projectId === projectId &&
        this.belongsToProjectThread(r, projectId) &&
        (r.status === "active" || r.heldCount > 0),
    );
  }

  /** Reloads the open runs and the details already shown. */
  async refresh(): Promise<void> {
    const seq = ++this.listSeq;
    let runs: RequirementsRun[];
    try {
      runs = normalizeRuns(await this.call({ op: "requirements_list", open_only: true }));
    } catch {
      return;
    }
    if (seq !== this.listSeq) return;
    this.runs = runs;
    const shown = new Set([...Object.keys(this.details), ...this.runs.map((r) => r.runId)]);
    await Promise.all([...shown].map((id) => this.load(id)));
  }

  /** Loads one run's questions, answers and document. */
  async load(runId: string): Promise<RequirementsDetail | null> {
    const seq = (this.detailSeq.get(runId) ?? 0) + 1;
    this.detailSeq.set(runId, seq);
    try {
      const detail = normalizeDetail(await this.call({ op: "requirements_get", run_id: runId }));
      if (detail && this.detailSeq.get(runId) === seq) this.details = { ...this.details, [runId]: detail };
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
        ? { op: "requirements_resume", project_id: projectId }
        : { op: "requirements_resume" };
      await this.call(op);
    } catch {
      this.resumed.delete(key);
    }
    await this.refresh();
  }

  /**
   * On connecting to a tammad instance (`instance` names it; a restart of tammad is a new one):
   * every open run is picked up, and each thread resumes again when shown.
   */
  async connected(instance: string): Promise<void> {
    if (instance === this.instance) return;
    this.instance = instance;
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
      this.error = refusal(e);
      return false;
    }
  }

  /**
   * Says where a held chat message goes: the open questions, a new request, or nowhere
   * (dismissed). Once tammad took it the message is resolved there, so its card goes at once.
   */
  async route(runId: string, messageId: string, route: HeldRoute): Promise<boolean> {
    try {
      await this.call({ op: "requirements_route", run_id: runId, message_id: messageId, route });
      this.error = null;
      this.dropHeld(runId, messageId);
      await this.refresh();
      return true;
    } catch (e) {
      this.error = refusal(e);
      // A message tammad already resolved (another window, an earlier click) leaves its card.
      await this.refresh();
      return false;
    }
  }

  /** Forgets a held message tammad resolved, in the list and in the loaded detail. */
  private dropHeld(runId: string, messageId: string): void {
    const detail = this.details[runId];
    if (detail && detail.heldMessages.some((m) => m.messageId === messageId)) {
      const heldMessages = detail.heldMessages.filter((m) => m.messageId !== messageId);
      this.details = { ...this.details, [runId]: { ...detail, heldMessages, heldCount: heldMessages.length } };
    }
    this.runs = this.runs.map((r) => (r.runId === runId ? { ...r, heldCount: Math.max(0, r.heldCount - 1) } : r));
  }

  /** Explicitly retries a waiting requirements run (never resets a server run). */
  async continueRun(run: RequirementsRun): Promise<boolean> {
    try {
      const op: DaemonOp = run.workWorkflowId
        ? { op: "workflow_resume", workflow_id: run.workWorkflowId, wait: false }
        : { op: "requirements_resume", project_id: run.projectId, thread_id: run.threadId, run_id: run.runId };
      await this.call(op);
      this.error = null;
      await this.refresh();
      return true;
    } catch (e) {
      this.error = refusal(e);
      await this.refresh();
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
      this.error = refusal(e);
      return false;
    }
  }

  /** Test helper: forget everything. */
  reset(): void {
    this.runs = [];
    this.details = {};
    this.error = null;
    this.focusRun = null;
    this.instance = "";
    this.resumed.clear();
    this.listSeq = 0;
    this.detailSeq.clear();
  }
}

export const requirements = new RequirementsStore();
