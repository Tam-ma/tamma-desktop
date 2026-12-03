/**
 * The demo daemon's requirements stage (`requirements.*`), in tammad's wire shapes: one run on
 * the demo project's thread, waiting for answers in round 1, with a chat message held while it
 * waits. Answering moves it to the document; approving or cancelling ends it.
 */
import type { DaemonOp } from "../../lib/ipc/daemon-ops";
import { TransportError } from "../../lib/ipc/transport";

type RequirementsOp = Extract<DaemonOp, { op: `requirements_${string}` }>;

interface DemoRun {
  run_id: string;
  project_id: string;
  thread_id: string;
  status: string;
  phase: string;
  stage: string;
  round: number;
  max_rounds: number;
  waiting_for: string;
  wait: Record<string, unknown> | null;
  origin: string;
  engine: string;
  last_error: string | null;
  started_at_ms: number;
  updated_at_ms: number;
}

const QUESTIONS = [
  { id: "q-who", text: "Who should be able to export invoices?", options: ["Admins only", "Everyone on the team"] },
  { id: "q-format", text: "Which file format do you need?", options: ["CSV", "PDF"] },
];

const DOCUMENT = [
  "What gets built: an Export button on the Invoices page for admins.",
  "",
  "Acceptance criteria:",
  "- AC-1 Admins can export the invoices they see as CSV.",
  "- AC-2 Other people do not see the button.",
  "",
  "Out of scope: PDF export.",
].join("\n");

export class DemoRequirements {
  private run: DemoRun;
  private held: { message_id: string; text: string }[] = [{ message_id: "m-held-1", text: "Also, can we add a date filter?" }];
  private answers: { round: number; answers: { question_id: string; answer: string }[]; note: string | null }[] = [];
  private document: string | null = null;

  constructor(private readonly now: () => number) {
    const at = now() - 4 * 60_000;
    this.run = {
      run_id: "req-demo-1",
      project_id: "tamma-desktop",
      thread_id: "orc:tamma-desktop",
      status: "active",
      phase: "human",
      stage: "ask",
      round: 1,
      max_rounds: 3,
      waiting_for: "human",
      wait: this.askWait(),
      origin: "chat",
      engine: "local",
      last_error: null,
      started_at_ms: at,
      updated_at_ms: at,
    };
  }

  private askWait(): Record<string, unknown> {
    return {
      wait_id: "w-ask-1",
      stage_id: "ask",
      kind: "question",
      question: "Tamma has questions before it plans this work.",
      options: [
        { id: "answer", label: "Answer" },
        { id: "proceed", label: "Proceed with assumptions" },
        { id: "escalate", label: "Escalate" },
      ],
      questions: QUESTIONS,
      expires_at_ms: null,
    };
  }

  private view(): Record<string, unknown> {
    const human = this.run.phase === "human" && this.run.waiting_for === "human";
    return {
      ...this.run,
      name: "Gathering requirements",
      waiting_for_you: this.run.status === "active" && human,
      held_count: this.held.length,
      title: "Export invoices",
      work_definition_id: "adl.plan",
    };
  }

  private open(): boolean {
    return this.run.status === "active";
  }

  private check(runId: string): void {
    if (runId !== this.run.run_id) throw new TransportError("DAEMON.RPC_ERROR", "unknown requirements run");
  }

  handle(op: RequirementsOp): unknown {
    switch (op.op) {
      case "requirements_list":
      case "requirements_resume": {
        const listed = (op.op === "requirements_list" && op.open_only === false) || this.open() || this.held.length > 0;
        const runs = listed ? [this.view()] : [];
        return { runs: op.project_id && op.project_id !== this.run.project_id ? [] : runs };
      }
      case "requirements_get":
        this.check(op.run_id);
        return {
          ...this.view(),
          questions: QUESTIONS,
          answers: this.answers,
          document: this.document,
          assumption_reason: null,
          held_messages: this.held,
        };
      case "requirements_respond": {
        this.check(op.run_id);
        const wait = this.run.wait;
        if (!this.open() || !wait || wait["wait_id"] !== op.wait_id) {
          throw new TransportError("DAEMON.CONFLICT", "These questions were already answered.");
        }
        this.run.updated_at_ms = this.now();
        if (op.choice === "approve") {
          this.run = { ...this.run, status: "completed", phase: "done", waiting_for: "none", wait: null };
          return { status: "completed" };
        }
        if (op.choice === "escalate") {
          this.run = { ...this.run, status: "escalated", phase: "done", waiting_for: "none", wait: null };
          return { status: "escalated" };
        }
        if (op.choice === "answer") {
          this.answers.push({ round: this.run.round, answers: op.answers ?? [], note: op.note ?? null });
        }
        this.document = DOCUMENT;
        this.run = {
          ...this.run,
          stage: "approve",
          wait: {
            wait_id: `w-approve-${this.answers.length + 1}`,
            stage_id: "approve",
            kind: "plan_decision",
            question: "Approve these requirements?",
            options: [
              { id: "approve", label: "Approve" },
              { id: "change", label: "Change" },
            ],
            questions: [],
            expires_at_ms: null,
          },
        };
        return { status: "active" };
      }
      case "requirements_route":
        this.check(op.run_id);
        this.held = this.held.filter((m) => m.message_id !== op.message_id);
        return { routed: op.route };
      case "requirements_cancel":
        this.check(op.run_id);
        this.run = { ...this.run, status: "cancelled", phase: "done", waiting_for: "none", wait: null, updated_at_ms: this.now() };
        return { status: "cancelled" };
    }
  }
}
