/**
 * Debugging and test-first coding runs (`adl.debug` / `desktop-debug`, `adl.coding` /
 * `desktop-coding`). A bug whose cause is unknown is hunted step by step: evidence, a
 * reproduction, hypotheses tested one at a time, the root cause, the fix and its verification.
 * A code task is written test-first; when its tests keep failing, a debug run finds the cause
 * and the coding run tries again with it.
 *
 * This store reads the runs (the sidebar list and the thread's cards) and sends the person's
 * answers and cancels. Payloads from tammad are untrusted, so every reader is defensive.
 * Nothing here is stored in the browser: tammad keeps the runs, and they survive a restart.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull, type DaemonOp } from "../ipc/daemon-ops";
import { toTransportError } from "../ipc/transport";
import { daemon } from "../stores/daemon.svelte";
import { formatCommandArgv } from "../stores/projection";

/** Longest answer or note (characters), as tammad accepts. */
export const MAX_DEVRUN_ANSWER = 8000;
/** Longest document body shown in the thread (characters). */
const MAX_DOC_CHARS = 64_000;
/** How long an ended run's card stays in the thread (ms). */
export const ENDED_SHOWN_MS = 30 * 60_000;

const ID_RE = /^[A-Za-z0-9._:-]{1,128}$/;
const SHA_RE = /^[0-9a-f]{64}$/;

export type DevKind = "debug" | "coding";

export const DEBUG_STAGES = [
  "intake",
  "gather",
  "instrument",
  "reproduce",
  "hypothesize",
  "experiment",
  "root_cause",
  "root_cause_review",
  "fix",
  "verify",
  "review",
] as const;
export const CODING_STAGES = ["design", "red", "green", "red_review", "refactor", "verify", "self_review"] as const;
export const CODING_SESSION_STAGES = ["tdd", "verify"] as const;
const STAGES: Record<DevKind, ReadonlySet<string>> = {
  debug: new Set(DEBUG_STAGES),
  coding: new Set([...CODING_STAGES, ...CODING_SESSION_STAGES]),
};

/** The answers a person may give at a run's wait (`retry`: try the step again after the agent's shell was fixed, or go on with a direction; `known_issue`… `tech_debt_fix_next` settle a stuck self-review as done with a known issue or tech debt; `restore_red_tests` and `approve_red_edit` decide red tests a passing attempt edited without a reason; `back_to_coding` ends a debug hand-off with a direction for coding; `approve` and `skip` answer the request to file the deferred findings as an issue, and `approve` alone lets a refused action run; `accept` and `revise` settle a review that keeps refusing the change). */
export const PERSON_CHOICES = ["answer", "proceed", "more_info", "no_repro", "escalate", "retry", "abort", "known_issue", "known_issue_fix_next", "tech_debt", "tech_debt_fix_next", "restore_red_tests", "approve_red_edit", "back_to_coding", "approve", "skip", "accept", "revise"] as const;
export type DevChoice = (typeof PERSON_CHOICES)[number];
const CHOICES = new Set<string>(PERSON_CHOICES);

const HYPOTHESIS_STATUSES = new Set(["untested", "confirmed", "ruled_out", "inconclusive"]);
const CHECK_STATUSES = new Set(["done", "failed", "n/a", "unavailable", "not_applicable"]);
const DOC_KINDS = new Set(["plan", "patch", "review", "test_report", "summary", "other"]);

/** Keeps the first item per key (ids arrive from a model; repeats would break keyed lists). */
function uniqueBy<T>(items: T[], key: (item: T) => string): T[] {
  const seen = new Set<string>();
  return items.filter((item) => {
    const k = key(item);
    if (seen.has(k)) return false;
    seen.add(k);
    return true;
  });
}

export interface DevQuestion {
  id: string;
  text: string;
  options: string[];
}

export interface DevWait {
  waitId: string;
  stageId: string;
  kind: string;
  /** `clarifying_questions`, `not_reproduced`, `no_root_cause`, `needs_debug` or another code. */
  reasonCode: string | null;
  question: string;
  /** The choices offered, by id. */
  options: string[];
  questions: DevQuestion[];
  expiresAtMs: number | null;
}

export interface DevCheck {
  stage: string;
  id: string;
  status: string;
}

export interface DebugSummary {
  environment: string | null;
  reproduced: boolean | null;
  evidence: string | null;
  confirmed: string | null;
  masking: string[];
  matchesRootCause: boolean | null;
  checks: DevCheck[];
  rootCauseSha256: string | null;
  fixSha256: string | null;
}

/** Why Tamma did not accept red's measured result (tammad's closed codes). */
export const RED_REFUSALS = ["no_new_tests", "tests_already_pass", "old_test_broke", "old_test_missing", "unnamed", "test_error", "no_evidence"] as const;
export type RedRefusal = (typeof RED_REFUSALS)[number];

/** Why a coding run handed its change to debugging (the local policy's closed codes); any
 * other code reads as `other`, never as failing tests. */
export const HANDOFF_FAILURES = ["tests_not_passing", "tests_not_run", "step_failed", "evidence_missing", "red_tests_edited", "red_change_rejected", "review_not_approved", "blocked", "turn_stopped"] as const;
export type HandoffFailure = (typeof HANDOFF_FAILURES)[number] | "other";

export interface CodingSummary {
  testsWritten: number | null;
  testsFailed: number | null;
  /** Why the last red result was not accepted; `null` once it is. */
  redRefused: RedRefusal | null;
  redTestsSha256: string | null;
  testsPassed: boolean | null;
  /** Whether Tamma ran the tests and saw them end (`false`: they did not run; `null`: not said). */
  testsRan: boolean | null;
  lintPassed: boolean | null;
  lintRan: boolean | null;
  /** The lint command the run checks with, as typed (`null`: the run has none). */
  lintCommand: string | null;
  checks: DevCheck[];
  debugRuns: { runId: string; status: string; stage: string }[];
  debugRounds: number;
  /** A revision (a review's or a done check's repair): its red may add no new tests, or tests
   * that already pass, so its counts are not a test-first result. */
  revision: boolean;
  /** Why the run last handed the change to debugging; `null`: it has not, or did not say. */
  handoffFailure: HandoffFailure | null;
  /** Whether the run is currently in one-session TDD mode (`["tdd", "verify"]`). */
  singleSession: boolean;
}

export interface DevRun {
  runId: string;
  kind: DevKind;
  /** `local` (no seat) or `brain` (Tamma AI). */
  engine: string;
  projectId: string;
  threadId: string;
  parentRunId: string | null;
  workWorkflowId: string | null;
  /** `active`, `completed`, `escalated`, `halted` or `cancelled`. */
  status: string;
  stage: string;
  round: number;
  /** `step`, `human`, `debug` (a coding run waiting on its debug run) or `none`. */
  waitingFor: string;
  waitingForYou: boolean;
  wait: DevWait | null;
  outcomeCode: string | null;
  lastError: string | null;
  /** The closed code of the last error, e.g. `DEVRUN.AGENT.RECONCILE_REQUIRED`. */
  lastErrorCode: string | null;
  /** Why filing the deferred review findings failed: `no_permission`, `no_token` or `failed`. */
  fileIssueFailure: FileIssueFailure | null;
  answeredBy: string | null;
  title: string | null;
  debug: DebugSummary | null;
  coding: CodingSummary | null;
  startedAtMs: number;
  updatedAtMs: number;
}

export type FileIssueFailure = "no_permission" | "no_token" | "failed";
const FILE_ISSUE_FAILURES: readonly string[] = ["no_permission", "no_token", "failed"];

export interface Hypothesis {
  id: string;
  rank: number;
  round: number;
  text: string;
  evidenceFor: string;
  evidenceAgainst: string;
  experiment: string;
  status: string;
}

export interface Experiment {
  hypothesisId: string;
  round: number;
  prediction: string;
  result: string;
  evidence: string;
}

export interface DevDocument {
  stage: string;
  stepSeq: number;
  kind: string;
  sha256: string;
  byteLen: number;
  body: string;
}

export interface DevDetail extends DevRun {
  hypotheses: Hypothesis[];
  experiments: Experiment[];
  /** Every question asked, in this computer's wording. */
  questions: DevQuestion[];
  documents: DevDocument[];
  children: DevRun[];
}

function boolOrNull(v: unknown): boolean | null {
  return typeof v === "boolean" ? v : null;
}

function normalizeQuestions(v: unknown): DevQuestion[] {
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

function normalizeWait(v: unknown): DevWait | null {
  const o = obj(v);
  const waitId = s(o["wait_id"]);
  if (!ID_RE.test(waitId)) return null;
  const reason = sOrNull(o["reason_code"]);
  return {
    waitId,
    stageId: s(o["stage_id"]),
    kind: s(o["kind"], "question"),
    reasonCode: reason && ID_RE.test(reason) ? reason : null,
    question: s(o["question"]).slice(0, 1000),
    options: uniqueBy(
      arr(o["options"])
        .map((x) => s(obj(x)["id"]))
        .filter((id) => ID_RE.test(id)),
      (id) => id,
    ).slice(0, 8),
    questions: normalizeQuestions(o["questions"]),
    expiresAtMs: (() => {
      const rawExpires = nOrNull(o["expires_at_ms"]);
      return rawExpires !== null && rawExpires > 0 ? rawExpires : null;
    })(),
  };
}

function normalizeChecks(v: unknown): DevCheck[] {
  return arr(v)
    .map((x) => {
      const c = obj(x);
      return { stage: s(c["stage"]), id: s(c["id"]), status: s(c["status"]) };
    })
    .filter((c) => ID_RE.test(c.id) && CHECK_STATUSES.has(c.status))
    .slice(0, 64);
}

function sha(v: unknown): string | null {
  const x = sOrNull(v);
  return x && SHA_RE.test(x) ? x : null;
}

function normalizeDebugSummary(v: unknown): DebugSummary {
  const o = obj(v);
  return {
    environment: sOrNull(o["environment"]),
    reproduced: boolOrNull(o["reproduced"]),
    evidence: sOrNull(o["evidence"]),
    confirmed: sOrNull(o["confirmed"]),
    masking: arr(o["masking"])
      .map((m) => s(m))
      .filter((m) => ID_RE.test(m))
      .slice(0, 8),
    matchesRootCause: boolOrNull(o["matches_root_cause"]),
    checks: normalizeChecks(o["checks"]),
    rootCauseSha256: sha(o["root_cause_sha256"]),
    fixSha256: sha(o["fix_sha256"]),
  };
}

function normalizeCodingSummary(v: unknown): CodingSummary {
  const o = obj(v);
  return {
    testsWritten: nOrNull(o["tests_written"]),
    testsFailed: nOrNull(o["tests_failed"]),
    redRefused: RED_REFUSALS.find((c) => c === o["red_refused"]) ?? null,
    redTestsSha256: sha(o["red_tests_sha256"]),
    testsPassed: boolOrNull(o["tests_passed"]),
    testsRan: boolOrNull(o["tests_ran"]),
    lintPassed: boolOrNull(o["lint_passed"]),
    lintRan: boolOrNull(o["lint_ran"]),
    lintCommand: formatCommandArgv(o["lint_command"]),
    checks: normalizeChecks(o["checks"]),
    debugRuns: arr(o["debug_runs"])
      .map((x) => {
        const r = obj(x);
        return { runId: s(r["run_id"]), status: s(r["status"]), stage: s(r["stage"]) };
      })
      .filter((r) => ID_RE.test(r.runId))
      .slice(0, 8),
    debugRounds: n(o["debug_rounds"]),
    revision: b(o["revision"]),
    handoffFailure: handoffFailure(o["handoff_failure"]),
    singleSession: b(o["single_session"]),
  };
}

function handoffFailure(v: unknown): HandoffFailure | null {
  const code = sOrNull(v);
  if (code === null) return null;
  return HANDOFF_FAILURES.find((c) => c === code) ?? "other";
}

export function normalizeRun(v: unknown): DevRun | null {
  const o = obj(v);
  const runId = s(o["run_id"]);
  const projectId = s(o["project_id"]);
  const kind = s(o["kind"]);
  if (!ID_RE.test(runId) || !projectId || (kind !== "debug" && kind !== "coding")) return null;
  const stage = s(o["stage"]);
  const title = sOrNull(o["title"]);
  const parent = sOrNull(o["parent_run_id"]);
  const work = sOrNull(o["work_workflow_id"]);
  const outcome = sOrNull(o["outcome_code"]);
  const errorCode = sOrNull(o["last_error_code"]);
  return {
    runId,
    kind,
    engine: s(o["engine"]) === "brain" ? "brain" : "local",
    projectId,
    threadId: s(o["thread_id"]),
    parentRunId: parent && ID_RE.test(parent) ? parent : null,
    workWorkflowId: work && ID_RE.test(work) ? work : null,
    status: s(o["status"], "active"),
    stage: STAGES[kind].has(stage) ? stage : "start",
    round: n(o["round"]),
    waitingFor: s(o["waiting_for"], "none"),
    waitingForYou: b(o["waiting_for_you"]),
    wait: o["wait"] ? normalizeWait(o["wait"]) : null,
    outcomeCode: outcome && ID_RE.test(outcome) ? outcome : null,
    lastError: sOrNull(o["last_error"]),
    lastErrorCode: errorCode && ID_RE.test(errorCode) ? errorCode : null,
    fileIssueFailure: FILE_ISSUE_FAILURES.includes(s(o["file_issue_failure"])) ? (s(o["file_issue_failure"]) as FileIssueFailure) : null,
    answeredBy: sOrNull(o["answered_by"]),
    title: title ? title.slice(0, 200) : null,
    debug: kind === "debug" ? normalizeDebugSummary(o["summary"]) : null,
    coding: kind === "coding" ? normalizeCodingSummary(o["summary"]) : null,
    startedAtMs: n(o["started_at_ms"]),
    updatedAtMs: n(o["updated_at_ms"]),
  };
}

export function normalizeRuns(v: unknown): DevRun[] {
  return arr(obj(v)["runs"]).flatMap((r) => {
    const run = normalizeRun(r);
    return run ? [run] : [];
  });
}

export function normalizeDetail(v: unknown): DevDetail | null {
  const run = normalizeRun(v);
  if (!run) return null;
  const o = obj(v);
  return {
    ...run,
    hypotheses: uniqueBy(
      arr(o["hypotheses"])
        .map((x) => {
          const h = obj(x);
          const status = s(h["status"], "untested");
          return {
            id: s(h["id"]),
            rank: n(h["rank"]),
            round: n(h["round"]),
            text: s(h["text"]).slice(0, 2000),
            evidenceFor: s(h["evidence_for"]).slice(0, 2000),
            evidenceAgainst: s(h["evidence_against"]).slice(0, 2000),
            experiment: s(h["experiment"]).slice(0, 2000),
            status: HYPOTHESIS_STATUSES.has(status) ? status : "untested",
          };
        })
        .filter((h) => /^h[0-9]{1,2}$/.test(h.id)),
      (h) => `${h.round}:${h.id}`,
    ).slice(0, 64),
    experiments: arr(o["experiments"])
      .map((x) => {
        const e = obj(x);
        const result = s(e["result"]);
        return {
          hypothesisId: s(e["hypothesis_id"]),
          round: n(e["round"]),
          prediction: s(e["prediction"]).slice(0, 2000),
          result: HYPOTHESIS_STATUSES.has(result) ? result : "inconclusive",
          evidence: s(e["evidence"]).slice(0, 2000),
        };
      })
      .filter((e) => /^h[0-9]{1,2}$/.test(e.hypothesisId))
      .slice(0, 64),
    questions: normalizeQuestions(o["questions"]),
    documents: arr(o["documents"])
      .map((x) => {
        const d = obj(x);
        const kind = s(d["kind"]);
        return {
          stage: s(d["stage"]),
          stepSeq: n(d["step_seq"]),
          kind: DOC_KINDS.has(kind) ? kind : "other",
          sha256: s(d["sha256"]),
          byteLen: n(d["byte_len"]),
          body: s(d["body"]).slice(0, MAX_DOC_CHARS),
        };
      })
      .filter((d) => SHA_RE.test(d.sha256))
      .slice(0, 128),
    children: arr(o["children"]).flatMap((c) => {
      const child = normalizeRun(c);
      return child ? [child] : [];
    }),
  };
}

export interface KeyDocuments {
  /** What the hunt gathered (the gather stage's document). */
  evidence: DevDocument | null;
  /** The reproduction (the reproduce stage's report). */
  regression: DevDocument | null;
  rootCause: DevDocument | null;
  fix: DevDocument | null;
}

export const NO_DOCUMENTS: KeyDocuments = { evidence: null, regression: null, rootCause: null, fix: null };

/** The evidence, the reproduction, the root-cause document and the fix: the latest of each. */
export function keyDocuments(detail: DevDetail): KeyDocuments {
  const last = (pred: (d: DevDocument) => boolean) => [...detail.documents].reverse().find(pred) ?? null;
  return {
    evidence: last((d) => d.stage === "gather"),
    regression: last((d) => d.stage === "reproduce"),
    rootCause: last((d) => d.stage === "root_cause"),
    fix: last((d) => d.stage === "fix" && d.kind === "patch"),
  };
}

class DevRunsStore {
  /** Runs across every project: open ones, and ones that ended recently (the thread shows them). */
  runs = $state<DevRun[]>([]);
  /** Loaded details by run id (the thread card). */
  details = $state<Record<string, DevDetail>>({});
  /** The last refusal, in plain words. */
  error = $state<string | null>(null);
  /** The run the person opened from the sidebar (its card is brought into view). */
  focusRun = $state<string | null>(null);
  /** Ended runs the person closed in the thread. */
  dismissed = $state<string[]>([]);
  /** Runs the person opened from a hand-off: shown in the thread however long ago they ended. */
  revealed = $state<string[]>([]);
  /** The tammad instance runs were last resumed on; empty until connected. */
  instance = $state("");
  private resumed = new Set<string>();
  private listSeq = 0;
  private detailSeq = new Map<string, number>();

  private async call(op: DaemonOp): Promise<unknown> {
    return daemon.request("daemon_call", { op });
  }

  /**
   * Whether `r` belongs to `projectId`'s main thread: legacy `orc:<project>` runs, or flow
   * sub-thread runs (`wf-...`, its `workWorkflowId`, or its own `runId`), mirroring Rust's
   * `narrates_to_project`.
   */
  private belongsToProjectThread(r: DevRun, projectId: string): boolean {
    return (
      r.threadId === `orc:${projectId}` ||
      r.threadId === r.runId ||
      (r.workWorkflowId !== null && r.threadId === r.workWorkflowId) ||
      r.threadId.startsWith("wf-")
    );
  }

  /** The runs a project's thread shows: open ones, and ones that ended a short while ago. */
  inProject(projectId: string | null, now = Date.now()): DevRun[] {
    if (!projectId) return [];
    return this.runs.filter(
      (r) =>
        r.projectId === projectId &&
        this.belongsToProjectThread(r, projectId) &&
        !this.dismissed.includes(r.runId) &&
        (r.status === "active" || this.revealed.includes(r.runId) || now - r.updatedAtMs < ENDED_SHOWN_MS),
    );
  }

  /** Runs still going, for the sidebar. */
  ongoing(): DevRun[] {
    return this.runs.filter((r) => r.status === "active");
  }

  /**
   * Reloads the runs and the details already shown. Open runs are read on their own, so many
   * recently ended runs never push an open one out of the list.
   */
  async refresh(): Promise<void> {
    const seq = ++this.listSeq;
    let open: DevRun[];
    let recent: DevRun[];
    try {
      [open, recent] = await Promise.all([
        this.call({ op: "devruns_list", open_only: true, limit: 200 }).then(normalizeRuns),
        this.call({ op: "devruns_list", open_only: false, limit: 50 }).then(normalizeRuns),
      ]);
    } catch {
      return;
    }
    if (seq !== this.listSeq) return;
    const now = Date.now();
    const kept = new Map<string, DevRun>();
    for (const r of [...open, ...recent]) {
      const shown = r.status === "active" || this.revealed.includes(r.runId) || now - r.updatedAtMs < ENDED_SHOWN_MS;
      if (shown && !kept.has(r.runId)) kept.set(r.runId, r);
    }
    // A revealed run older than the recent list keeps the copy the thread already has.
    for (const r of this.runs) if (this.revealed.includes(r.runId) && !kept.has(r.runId)) kept.set(r.runId, r);
    this.runs = [...kept.values()];
    const shown = new Set([...Object.keys(this.details), ...this.runs.map((r) => r.runId)]);
    await Promise.all([...shown].map((id) => this.load(id)));
  }

  /** Loads one run's evidence, hypotheses, experiments and documents. */
  async load(runId: string): Promise<DevDetail | null> {
    const seq = (this.detailSeq.get(runId) ?? 0) + 1;
    this.detailSeq.set(runId, seq);
    try {
      const detail = normalizeDetail(await this.call({ op: "devruns_get", run_id: runId }));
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
        ? { op: "devruns_resume", project_id: projectId }
        : { op: "devruns_resume" };
      await this.call(op);
    } catch {
      this.resumed.delete(key);
    }
    await this.refresh();
  }

  /**
   * On connecting to a tammad instance (a restart of tammad is a new one): resume again. A
   * reconnect to the same instance reads the runs again (a read that failed is not left empty).
   */
  async connected(instance: string): Promise<void> {
    if (instance === this.instance) {
      if (!this.resumed.has("*")) await this.resume();
      else await this.refresh();
      return;
    }
    this.instance = instance;
    this.resumed.clear();
    await this.resume();
  }

  /** Sends the person's answer. Returns whether tammad took it. */
  async respond(
    run: DevRun,
    choice: DevChoice,
    input: { answers?: { questionId: string; answer: string }[]; note?: string } = {},
  ): Promise<boolean> {
    const wait = run.wait;
    if (!wait || !CHOICES.has(choice)) return false;
    // `retry` only where the wait offers it (a broken agent shell); a hand-off retries itself.
    if (choice === "retry" && !wait.options.includes("retry")) return false;
    const answers = (input.answers ?? [])
      .map((a) => ({ question_id: a.questionId, answer: a.answer.trim().slice(0, MAX_DEVRUN_ANSWER) }))
      .filter((a) => a.answer.length > 0);
    const note = input.note?.trim().slice(0, MAX_DEVRUN_ANSWER);
    try {
      await this.call({
        op: "devruns_respond",
        run_id: run.runId,
        wait_id: wait.waitId,
        choice,
        ...(answers.length ? { answers } : {}),
        ...(note ? { note } : {}),
        command_id: crypto.randomUUID(),
      });
      this.error = null;
      await this.refresh();
      return true;
    } catch (e) {
      this.error = toTransportError(e).message;
      // The run may have moved on (an expired wait, an answer from elsewhere): show where it is.
      await this.refresh();
      return false;
    }
  }

  /** Explicitly retries a waiting debug/coding run (never resets a server run). */
  async continueRun(run: DevRun): Promise<boolean> {
    try {
      const op: DaemonOp = run.workWorkflowId
        ? { op: "workflow_resume", workflow_id: run.workWorkflowId, wait: false }
        : { op: "devruns_resume", project_id: run.projectId, thread_id: run.threadId, run_id: run.runId };
      await this.call(op);
      this.error = null;
      await this.refresh();
      return true;
    } catch (e) {
      this.error = toTransportError(e).message;
      await this.refresh();
      return false;
    }
  }

  /** Runs a held step again, once the person has checked the workspace. */
  async retry(runId: string): Promise<boolean> {
    try {
      await this.call({ op: "devruns_retry", run_id: runId, command_id: crypto.randomUUID() });
      this.error = null;
      await this.refresh();
      return true;
    } catch (e) {
      this.error = toTransportError(e).message;
      await this.refresh();
      return false;
    }
  }

  /** Stops the run (and the debug run it handed off to). */
  async cancel(runId: string): Promise<boolean> {
    try {
      await this.call({ op: "devruns_cancel", run_id: runId });
      this.error = null;
      await this.refresh();
      return true;
    } catch (e) {
      this.error = toTransportError(e).message;
      return false;
    }
  }

  /** Shows a run's card in its thread again (a debug hand-off opened from its coding run). */
  reveal(run: DevRun): void {
    this.dismissed = this.dismissed.filter((id) => id !== run.runId);
    if (!this.revealed.includes(run.runId)) this.revealed = [...this.revealed, run.runId];
    if (!this.runs.some((r) => r.runId === run.runId)) this.runs = [...this.runs, run];
    this.focusRun = run.runId;
  }

  /** Closes an ended run's card in the thread. */
  dismiss(runId: string): void {
    this.revealed = this.revealed.filter((id) => id !== runId);
    if (!this.dismissed.includes(runId)) this.dismissed = [...this.dismissed, runId];
  }

  /** Test helper: forget everything. */
  reset(): void {
    this.runs = [];
    this.details = {};
    this.error = null;
    this.focusRun = null;
    this.dismissed = [];
    this.revealed = [];
    this.instance = "";
    this.resumed.clear();
    this.listSeq = 0;
    this.detailSeq.clear();
  }
}

export const devruns = new DevRunsStore();
