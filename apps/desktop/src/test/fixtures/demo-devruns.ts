/**
 * The demo daemon's debug and coding runs (`devruns.*`), in tammad's wire shapes. On the demo
 * project's thread: a debug hunt that has ruled out one hypothesis and waits for the person
 * (no root cause confirmed yet), and a test-first coding run that stopped because its commit
 * needs approval. Answering moves the hunt to the root cause; cancelling ends it.
 */
import type { DaemonOp } from "../../lib/ipc/daemon-ops";
import { TransportError } from "../../lib/ipc/transport";

type DevrunsOp = Extract<DaemonOp, { op: `devruns_${string}` }>;

type Row = Record<string, unknown> & { run_id: string; status: string; updated_at_ms: number };

const sha = (c: string) => c.repeat(64);

const HYPOTHESES = [
  {
    id: "h1",
    rank: 1,
    round: 1,
    text: "The CSV writer drops rows when an invoice has no customer.",
    evidence_for: "The crash log names the CSV writer.",
    evidence_against: "Invoices without a customer export fine on their own.",
    experiment: "Export one invoice with and one without a customer.",
    status: "ruled_out",
  },
  {
    id: "h2",
    rank: 2,
    round: 1,
    text: "A date in the old format makes the parser panic.",
    evidence_for: "The failing export includes invoices from 2019.",
    evidence_against: "",
    experiment: "Export only the 2019 invoices.",
    status: "inconclusive",
  },
];

const EXPERIMENTS = [
  { hypothesis_id: "h1", round: 1, prediction: "Only the export with the missing customer fails.", result: "ruled_out", evidence: "Both exports succeeded." },
  { hypothesis_id: "h2", round: 1, prediction: "The 2019 export fails with a parse error.", result: "inconclusive", evidence: "It failed once in three runs." },
];

const DOCUMENTS = [
  { stage: "intake", step_seq: 1, kind: "summary", sha256: sha("a"), byte_len: 120, body: "Exporting invoices as CSV crashes for some accounts. Expected a CSV file." },
  { stage: "reproduce", step_seq: 4, kind: "test_report", sha256: sha("b"), byte_len: 90, body: "cargo test export_csv: 1 failed (panicked at 'invalid date')." },
];

export class DemoDevruns {
  private debug: Row;
  private coding: Row;
  private hypotheses = HYPOTHESES.map((h) => ({ ...h }));
  private documents = DOCUMENTS.map((d) => ({ ...d }));

  constructor(private readonly now: () => number) {
    const at = now();
    this.debug = {
      run_id: "dbg-demo-1",
      kind: "debug",
      workflow_id: "adl.debug",
      engine: "local",
      project_id: "tamma-desktop",
      thread_id: "orc:tamma-desktop",
      parent_run_id: null,
      work_workflow_id: "wf-demo-export",
      status: "active",
      phase: "human",
      stage: "experiment",
      step_seq: 7,
      round: 1,
      waiting_for: "human",
      wait: {
        wait_id: "w-dbg-1",
        stage_id: "experiment",
        kind: "question",
        reason_code: "no_root_cause",
        question: "Tamma has not confirmed a root cause yet.",
        options: [
          { id: "more_info", label: "More information" },
          { id: "escalate", label: "Hand to a person" },
        ],
        questions: [],
        expires_at_ms: null,
      },
      outcome_code: null,
      last_error: null,
      answered_by: null,
      title: "Fix crash on CSV export",
      summary: {
        environment: "target_runtime",
        reproduced: true,
        evidence: "enough",
        confirmed: null,
        masking: [],
        matches_root_cause: null,
        checks: [{ stage: "reproduce", id: "repro_test", status: "done" }],
        root_cause_sha256: null,
        fix_sha256: null,
      },
      started_at_ms: at - 12 * 60_000,
      updated_at_ms: at - 60_000,
    };
    this.coding = {
      run_id: "cod-demo-1",
      kind: "coding",
      workflow_id: "adl.coding",
      engine: "local",
      project_id: "tamma-desktop",
      thread_id: "orc:tamma-desktop",
      parent_run_id: null,
      work_workflow_id: "wf-demo-filter",
      status: "escalated",
      phase: "done",
      stage: "self_review",
      step_seq: 9,
      round: 0,
      waiting_for: "none",
      wait: null,
      outcome_code: "action_needs_approval",
      last_error: null,
      answered_by: null,
      title: "Add a date filter",
      summary: {
        tests_written: 3,
        tests_failed: 3,
        red_tests_sha256: sha("c"),
        tests_passed: true,
        lint_passed: true,
        checks: [
          { stage: "design", id: "acceptance", status: "done" },
          { stage: "verify", id: "regression", status: "done" },
        ],
        debug_runs: [],
        debug_rounds: 0,
      },
      started_at_ms: at - 30 * 60_000,
      updated_at_ms: at - 2 * 60_000,
    };
  }

  /**
   * The coding run waits on the person instead: its last attempt passed but changed the frozen
   * failing tests, so it offers to restore them, approve the change, or stop the run (the
   * `devrun-abort` screenshot scene).
   */
  waitOnRedEdit(): void {
    this.coding = {
      ...this.coding,
      status: "active",
      phase: "human",
      stage: "green",
      waiting_for: "human",
      outcome_code: null,
      wait: {
        wait_id: "w-cod-red-1",
        stage_id: "green",
        kind: "escalation",
        reason_code: "red_tests_edited",
        question: "The last attempt passed the tests but changed the failing tests written first, which are frozen, without saying why.",
        options: [{ id: "restore_red_tests" }, { id: "approve_red_edit" }, { id: "abort" }],
        questions: [],
        expires_at_ms: null,
      },
      updated_at_ms: this.now(),
    };
  }

  private view(row: Row): Record<string, unknown> {
    return {
      ...row,
      name: row["kind"] === "debug" ? "Debugging" : "Test-first coding",
      waiting_for_you: row.status === "active" && row["phase"] === "human" && row["waiting_for"] === "human",
    };
  }

  private row(runId: string): Row {
    if (runId === this.debug.run_id) return this.debug;
    if (runId === this.coding.run_id) return this.coding;
    throw new TransportError("DAEMON.RPC_ERROR", "unknown debug or coding run");
  }

  handle(op: DevrunsOp): unknown {
    switch (op.op) {
      case "devruns_list":
      case "devruns_resume": {
        const rows = [this.debug, this.coding].filter((r) => (op.op === "devruns_list" && op.open_only === false) || r.status === "active");
        return { runs: op.project_id && op.project_id !== this.debug["project_id"] ? [] : rows.map((r) => this.view(r)) };
      }
      case "devruns_get": {
        const row = this.row(op.run_id);
        const debug = row === this.debug;
        return {
          ...this.view(row),
          hypotheses: debug ? this.hypotheses : [],
          experiments: debug ? EXPERIMENTS : [],
          questions: [],
          documents: debug ? this.documents : [],
          children: [],
        };
      }
      case "devruns_respond": {
        const row = this.row(op.run_id);
        const wait = row["wait"] as Record<string, unknown> | null;
        if (row.status !== "active" || !wait || wait["wait_id"] !== op.wait_id) {
          throw new TransportError("DAEMON.CONFLICT", "This question was already answered.");
        }
        if (op.choice === "escalate") {
          this.debug = { ...row, status: "escalated", phase: "done", waiting_for: "none", wait: null, outcome_code: "escalated", updated_at_ms: this.now() };
          return this.view(this.debug);
        }
        // More information confirms the second hypothesis: the hunt writes the root cause.
        this.hypotheses = this.hypotheses.map((h) => (h.id === "h2" ? { ...h, status: "confirmed" } : h));
        this.documents = [
          ...this.documents,
          { stage: "root_cause", step_seq: 8, kind: "other", sha256: sha("d"), byte_len: 140, body: "Root cause: invoices from 2019 use the old date format, and parse_date() panics on it instead of converting it." },
        ];
        this.debug = { ...row, phase: "step", stage: "root_cause_review", waiting_for: "step", wait: null, answered_by: "person", updated_at_ms: this.now() };
        return this.view(this.debug);
      }
      case "devruns_retry":
        // No demo run is ever held (none has a last error), so the daemon answers as it does
        // for any run it is not holding.
        throw new TransportError("DAEMON.CONFLICT", "Tamma is not holding this step.");
      case "devruns_cancel": {
        const row = this.row(op.run_id);
        if (row.status !== "active") return this.view(row);
        const ended = { ...row, status: "cancelled", phase: "done", waiting_for: "none", wait: null, outcome_code: "cancelled", updated_at_ms: this.now() };
        if (row === this.debug) this.debug = ended;
        else this.coding = ended;
        return this.view(ended);
      }
    }
  }
}
