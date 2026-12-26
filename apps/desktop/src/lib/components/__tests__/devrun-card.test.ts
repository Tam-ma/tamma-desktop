import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { devruns, normalizeRun } from "../../devruns/devruns.svelte";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import DevRunCard from "../canvas/DevRunCard.svelte";

const sha = (c: string) => c.repeat(64);

function debugRun(runId: string, waitId: string, extra: Record<string, unknown> = {}) {
  return {
    run_id: runId,
    kind: "debug",
    project_id: "shop",
    thread_id: "orc:shop",
    status: "active",
    stage: "intake",
    waiting_for: "human",
    waiting_for_you: true,
    wait: {
      wait_id: waitId,
      stage_id: "intake",
      kind: "question",
      reason_code: "clarifying_questions",
      options: [{ id: "answer" }, { id: "proceed" }, { id: "escalate" }],
      questions: [{ id: "s1q1", text: "Which format crashes?", options: ["CSV", "PDF"] }],
    },
    summary: {},
    ...extra,
  };
}

function serve(detail: (op: Extract<DaemonOp, { op: "devruns_get" }>) => unknown, sent: DaemonOp[] = []) {
  vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
    sent.push(args.op);
    if (args.op.op === "devruns_get") return detail(args.op);
    if (args.op.op === "devruns_list") return { runs: [] };
    return {};
  }) as never);
  return sent;
}

afterEach(() => {
  cleanup();
  devruns.reset();
  vi.restoreAllMocks();
});

describe("DevRunCard", () => {
  it("uses readable check names and statuses in the expandable checklist", () => {
    const checks = [
      { stage: "fix", id: "failure_path_tests", status: "done" },
      { stage: "fix", id: "error_handling", status: "not_applicable" },
      { stage: "fix", id: "future_check", status: "failed" },
    ];
    const run = normalizeRun(debugRun("dbg-checks", "w", { summary: { checks } }))!;
    render(DevRunCard, { props: { run } });
    const list = screen.getByTestId("devrun-checks");
    expect(list).toHaveTextContent("Failure path tests");
    expect(list).toHaveTextContent("Error handling · Not applicable");
    expect(list).toHaveTextContent("Another check");
    expect(list.textContent).not.toContain("_");
  });

  it("never carries answers typed for one run into another with the same wait id", async () => {
    serve(() => ({ ...debugRun("dbg-a", "w-1"), hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    const { rerender } = render(DevRunCard, { props: { run: normalizeRun(debugRun("dbg-a", "w-1"))! } });
    await userEvent.type(screen.getByTestId("devrun-answer"), "CSV for A");
    await rerender({ run: normalizeRun(debugRun("dbg-b", "w-1"))! });
    await waitFor(() => expect(screen.getByTestId("devrun-answer")).toHaveValue(""));
  });

  it("says why filing the deferred findings failed, in closed words, and ignores unknown reasons", async () => {
    const { rerender } = render(DevRunCard, { props: { run: normalizeRun(debugRun("dbg-f", "w-1", { file_issue_failure: "no_token" }))! } });
    expect(screen.getByTestId("devrun-file-issue-failed").textContent).toBe(en["devruns.fileIssueFailed.no_token"]);
    await rerender({ run: normalizeRun(debugRun("dbg-f", "w-1", { file_issue_failure: "no_permission" }))! });
    expect(screen.getByTestId("devrun-file-issue-failed").textContent).toBe(en["devruns.fileIssueFailed.no_permission"]);
    await rerender({ run: normalizeRun(debugRun("dbg-f", "w-1", { file_issue_failure: "token ghp_x leaked" }))! });
    expect(screen.queryByTestId("devrun-file-issue-failed")).toBeNull();
    for (const reason of ["no_permission", "no_token", "failed"] as const) {
      expect(ar[`devruns.fileIssueFailed.${reason}`]).toBeTruthy();
    }
  });

  it("answers with a suggested option, once, and offers only the wait's choices", async () => {
    const sent = serve(() => ({ ...debugRun("dbg-a", "w-1"), hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(debugRun("dbg-a", "w-1"))! } });
    expect(screen.getAllByTestId("devrun-choice").map((b) => b.dataset["choice"])).toEqual(["proceed", "escalate"]);
    expect(screen.getByTestId("devrun-send")).toBeDisabled();
    await userEvent.click(screen.getAllByTestId("devrun-suggested")[1]!);
    await userEvent.click(screen.getByTestId("devrun-send"));
    const responds = sent.filter((o) => o.op === "devruns_respond");
    expect(responds).toHaveLength(1);
    expect(responds[0]).toMatchObject({ choice: "answer", answers: [{ question_id: "s1q1", answer: "PDF" }] });
  });

  it("shows hypotheses, experiments, the root cause, the fix and a rejected masking fix", async () => {
    const ended = {
      ...debugRun("dbg-a", "w-1"),
      status: "completed",
      stage: "review",
      wait: null,
      waiting_for_you: false,
      summary: { reproduced: true, masking: ["error_swallowed"], matches_root_cause: true },
    };
    serve(() => ({
      ...ended,
      hypotheses: [
        { id: "h1", rank: 1, round: 1, text: "Old dates make the parser panic", evidence_for: "2019 invoices fail", status: "confirmed" },
        { id: "h2", rank: 2, round: 1, text: "Missing customers drop rows", status: "ruled_out" },
      ],
      experiments: [{ hypothesis_id: "h1", round: 1, prediction: "2019 export fails", result: "confirmed" }],
      questions: [],
      documents: [
        { stage: "root_cause", step_seq: 8, kind: "other", sha256: sha("a"), body: "ROOT-CAUSE-BODY" },
        { stage: "fix", step_seq: 9, kind: "patch", sha256: sha("b"), body: "FIX-DIFF-BODY" },
      ],
      children: [],
    }));
    render(DevRunCard, { props: { run: normalizeRun(ended)! } });
    await waitFor(() => expect(screen.getAllByTestId("devrun-hypothesis")).toHaveLength(2));
    expect(screen.getByTestId("devrun-status")).toHaveTextContent(en["devruns.status.debug.completed"]);
    expect(screen.getAllByTestId("devrun-hypothesis").map((h) => h.dataset["status"])).toEqual(["confirmed", "ruled_out"]);
    expect(screen.getByTestId("devrun-experiment")).toHaveTextContent("2019 export fails");
    expect(screen.getByTestId("devrun-root-cause")).toHaveTextContent("ROOT-CAUSE-BODY");
    expect(screen.getByTestId("devrun-fix")).toHaveTextContent("FIX-DIFF-BODY");
    expect(screen.getByTestId("devrun-masking")).toHaveTextContent(en["devruns.debug.masking"]);
    expect(screen.getByTestId("devrun-matches")).toHaveTextContent(en["devruns.yes"]);
    expect(screen.queryByTestId("devrun-cancel")).toBeNull();
    await userEvent.click(screen.getByTestId("devrun-dismiss"));
    expect(devruns.dismissed).toEqual(["dbg-a"]);
  });

  it("shows the coding run's counts, its hand-off to debugging, and a denied commit as an approval card", async () => {
    const run = {
      run_id: "cod-a",
      kind: "coding",
      project_id: "shop",
      thread_id: "orc:shop",
      status: "active",
      stage: "green",
      waiting_for: "debug",
      waiting_for_you: false,
      wait: { wait_id: "w-nd", stage_id: "green", kind: "question", reason_code: "needs_debug", options: [{ id: "retry" }, { id: "abort" }], questions: [] },
      summary: { tests_written: 4, tests_failed: 4, red_tests_sha256: sha("c"), tests_passed: false, debug_runs: [{ run_id: "dbg-h", status: "active", stage: "hypothesize" }] },
    };
    const child = { ...debugRun("dbg-h", "w-x"), stage: "hypothesize", wait: null, waiting_for_you: false, parent_run_id: "cod-a" };
    serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [child] }));
    const { rerender } = render(DevRunCard, { props: { run: normalizeRun(run)! } });
    expect(screen.getByTestId("devrun-status")).toHaveTextContent(en["devruns.status.handedOff"]);
    expect(screen.getByTestId("devrun-tests-written")).toHaveTextContent("4");
    expect(screen.getByTestId("devrun-tests-failed")).toHaveTextContent("4");
    // The hand-off answers itself: the person is never asked to retry.
    expect(screen.queryByTestId("devrun-choice")).toBeNull();
    await waitFor(() => expect(screen.getByTestId("devrun-handoff-run")).toBeInTheDocument());
    await userEvent.click(screen.getByTestId("devrun-handoff-open"));
    expect(devruns.focusRun).toBe("dbg-h");

    const denied = { ...run, status: "escalated", waiting_for: "none", wait: null, outcome_code: "action_denied" };
    await rerender({ run: normalizeRun(denied)! });
    expect(screen.getByTestId("devrun-approval")).toHaveTextContent(en["devruns.approval.deniedTitle"]);
    expect(screen.getByTestId("devrun-status")).toHaveTextContent(en["devruns.status.coding.escalated"]);
  });

  it("tells a repair kept by the existing tests from a test-first run, and says why it was handed to debugging (gridcalc-sort v0.1.54)", async () => {
    // The last card of that run: a done check's repair that wrote no new tests, its tests and
    // lint passing, handed to debugging because verify reported a failed step. The card said
    // "Tests written 0, Failing before the change 0" and "why the tests keep failing".
    const run = {
      run_id: "cod-g",
      kind: "coding",
      project_id: "gridcalc",
      thread_id: "orc:gridcalc",
      status: "active",
      stage: "verify",
      waiting_for: "step",
      waiting_for_you: false,
      wait: null,
      summary: { tests_written: 0, tests_failed: 0, tests_passed: true, tests_ran: true, lint_passed: true, lint_ran: true, revision: true, handoff_failure: "step_failed", debug_runs: [{ run_id: "dbg-g", status: "completed", stage: "review" }] },
    };
    const child = { ...debugRun("dbg-g", "w-x"), status: "completed", stage: "review", wait: null, waiting_for_you: false, parent_run_id: "cod-g" };
    serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [child] }));
    const { rerender } = render(DevRunCard, { props: { run: normalizeRun(run)! } });
    expect(screen.getByTestId("devrun-tests-written")).toHaveTextContent(en["devruns.coding.keptExistingTests"]);
    expect(screen.queryByTestId("devrun-tests-failed")).toBeNull();
    expect(screen.getByTestId("devrun-tests-passed")).toHaveTextContent(en["devruns.yes"]);
    await waitFor(() => expect(screen.getByTestId("devrun-handoff-run")).toBeInTheDocument());
    const hint = screen.getByTestId("devrun-handoff-hint");
    expect(hint).toHaveTextContent(en["devruns.handoff.hintDone"].replace("{reason}", en["devruns.handoff.reason.step_failed"]));
    expect(hint).not.toHaveTextContent(/tests (keep|kept) failing/);

    // While it debugs a failing-tests hand-off, it says so; an unknown code never claims it.
    const debugging = { ...run, stage: "green", waiting_for: "debug", summary: { ...run.summary, handoff_failure: "tests_not_passing" } };
    await rerender({ run: normalizeRun(debugging)! });
    expect(screen.getByTestId("devrun-handoff-hint")).toHaveTextContent(en["devruns.handoff.hint"].replace("{reason}", en["devruns.handoff.reason.tests_not_passing"]));
    await rerender({ run: normalizeRun({ ...debugging, summary: { ...run.summary, handoff_failure: "something_new" } })! });
    expect(screen.getByTestId("devrun-handoff-hint")).toHaveTextContent(en["devruns.handoff.reason.other"]);

    // A repair whose new tests already pass shows its counts and says why that is fine; a
    // first run's counts stand alone.
    await rerender({ run: normalizeRun({ ...run, summary: { ...run.summary, tests_written: 6, tests_failed: 0 } })! });
    expect(screen.getByTestId("devrun-tests-written")).toHaveTextContent("6");
    expect(screen.getByTestId("devrun-tests-failed")).toHaveTextContent("0");
    expect(screen.getByTestId("devrun-revision-hint")).toHaveTextContent(en["devruns.coding.revisionTestsPass"]);
    await rerender({ run: normalizeRun({ ...run, summary: { ...run.summary, revision: false } })! });
    expect(screen.getByTestId("devrun-tests-written")).toHaveTextContent("0");
    expect(screen.getByTestId("devrun-tests-failed")).toHaveTextContent("0");
    expect(screen.queryByTestId("devrun-revision-hint")).toBeNull();

    // Review of PR #627, finding 3: an unknown count is not "none new", and neither is a red
    // result Tamma refused; both keep the two rows.
    await rerender({ run: normalizeRun({ ...run, summary: { ...run.summary, tests_written: null, tests_failed: null } })! });
    expect(screen.getByTestId("devrun-tests-written")).toHaveTextContent("—");
    expect(screen.getByTestId("devrun-tests-written").dataset["kept"]).toBeUndefined();
    expect(screen.getByTestId("devrun-tests-failed")).toHaveTextContent("—");
    await rerender({ run: normalizeRun({ ...run, stage: "red", summary: { ...run.summary, red_refused: "no_new_tests" } })! });
    expect(screen.getByTestId("devrun-tests-written")).toHaveTextContent("0");
    expect(screen.getByTestId("devrun-tests-failed")).toHaveTextContent("0");
    expect(screen.getByTestId("devrun-red-refused")).toHaveTextContent(en["devruns.coding.redRefused.no_new_tests"]);
  });

  it("says why Tamma did not accept the failing tests while red runs again", async () => {
    const run = {
      run_id: "cod-r",
      kind: "coding",
      project_id: "shop",
      thread_id: "orc:shop",
      status: "active",
      stage: "red",
      waiting_for: "step",
      waiting_for_you: false,
      wait: null,
      summary: { tests_written: 72, tests_failed: 0, red_refused: "old_test_broke" },
    };
    serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    const { rerender } = render(DevRunCard, { props: { run: normalizeRun(run)! } });
    const why = screen.getByTestId("devrun-red-refused");
    expect(why).toHaveTextContent(en["devruns.coding.redRefused.old_test_broke"]);
    expect(why).toHaveTextContent(en["devruns.coding.redRefusedHint"]);
    expect(why.dataset["code"]).toBe("old_test_broke");
    expect(why).not.toHaveTextContent(en["devruns.coding.redRefusedAsked"]);
    // Once Tamma stops and asks, the card keeps the reason and says it is asking, not that it will.
    const asking = {
      ...run,
      waiting_for: "human",
      waiting_for_you: true,
      wait: { wait_id: "wait-red-1", stage_id: "red", kind: "escalation", reason_code: "repeating", question: "The failing tests were not accepted.", options: [{ id: "more_info" }, { id: "abort" }], questions: [] },
    };
    await rerender({ run: normalizeRun(asking)! });
    const asked = screen.getByTestId("devrun-red-refused");
    expect(asked).toHaveTextContent(en["devruns.coding.redRefused.old_test_broke"]);
    expect(asked).toHaveTextContent(en["devruns.coding.redRefusedAsked"]);
    expect(asked).not.toHaveTextContent(en["devruns.coding.redRefusedHint"]);
    // The step limit stops red with the same wait reason, after any mix of results: the hint
    // claims no count and no repeated result, so it is true at either wait.
    const stepLimit = {
      ...asking,
      wait: { ...asking.wait, wait_id: "wait-red-2", question: "Writing failing tests: the run took 40 steps without finishing. Tamma stopped instead of going on the same way." },
    };
    await rerender({ run: normalizeRun(stepLimit)! });
    expect(screen.getByTestId("devrun-red-refused")).toHaveTextContent(en["devruns.coding.redRefusedAsked"]);
    expect(en["devruns.coding.redRefusedAsked"]).not.toMatch(/three|3|same result/i);
    expect(ar["devruns.coding.redRefusedAsked"]).not.toMatch(/ثلاث|3|النتيجة نفسها/);
    // Accepted, or past red: nothing to explain.
    await rerender({ run: normalizeRun({ ...run, summary: { tests_written: 72, tests_failed: 72 } })! });
    expect(screen.queryByTestId("devrun-red-refused")).toBeNull();
    await rerender({ run: normalizeRun({ ...run, stage: "green" })! });
    expect(screen.queryByTestId("devrun-red-refused")).toBeNull();
  });

  it("stops at a broken agent shell with what it saw, and says tests that did not run did not run", async () => {
    const question = 'The agent cannot run commands: its last 5 shell commands all failed the same way ("Exit code 1"; the last one was `ls`).';
    const run = {
      run_id: "cod-s",
      kind: "coding",
      project_id: "shop",
      thread_id: "orc:shop",
      status: "active",
      stage: "red",
      waiting_for: "human",
      waiting_for_you: true,
      wait: { wait_id: "wait-shell-3", stage_id: "red", kind: "escalation", reason_code: "cannot_run_commands", question, options: [{ id: "retry" }, { id: "abort" }], questions: [] },
      summary: { tests_passed: null, tests_ran: false, lint_command: ["npm", "run", "lint"], lint_passed: null, lint_ran: false },
    };
    const sent = serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(run)! } });
    expect(screen.getByTestId("devrun-status")).toHaveTextContent(en["devruns.status.cannot_run_commands"].replace("{name}", en["devruns.name.coding"]));
    expect(screen.getByTestId("devrun-wait-question")).toHaveTextContent("Exit code 1");
    expect(screen.getByTestId("devrun-tests-passed")).toHaveTextContent(en["devruns.didNotRun"]);
    expect(screen.getByTestId("devrun-lint-passed")).toHaveTextContent(en["devruns.didNotRun"]);
    expect(screen.getAllByTestId("devrun-choice").map((b) => b.dataset["choice"])).toEqual(["retry", "abort"]);
    await userEvent.click(screen.getAllByTestId("devrun-choice")[0]!);
    expect(sent.filter((o) => o.op === "devruns_respond")[0]).toMatchObject({ choice: "retry" });
  });

  it("lets the person settle a stuck self-review as a known issue or tech debt", async () => {
    const run = {
      run_id: "cod-r",
      kind: "coding",
      project_id: "shop",
      thread_id: "orc:shop",
      status: "active",
      stage: "self_review",
      waiting_for: "human",
      waiting_for_you: true,
      wait: {
        wait_id: "wait-review-1",
        stage_id: "self_review",
        kind: "escalation",
        reason_code: "stuck",
        question: "The self-review is stuck on sum-fp.",
        options: [{ id: "known_issue_fix_next" }, { id: "known_issue" }, { id: "retry" }, { id: "tech_debt_fix_next" }, { id: "tech_debt" }, { id: "abort" }],
        questions: [],
      },
    };
    const sent = serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(run)! } });
    const choices = screen.getAllByTestId("devrun-choice");
    expect(choices.map((b) => b.dataset["choice"]).sort()).toEqual(["abort", "known_issue", "known_issue_fix_next", "retry", "tech_debt", "tech_debt_fix_next"]);
    const fixNext = choices.find((b) => b.dataset["choice"] === "known_issue_fix_next")!;
    expect(fixNext).toHaveTextContent(en["devruns.choice.known_issue_fix_next"]);
    await userEvent.click(fixNext);
    expect(sent.filter((o) => o.op === "devruns_respond")[0]).toMatchObject({ choice: "known_issue_fix_next" });
  });

  it("lets the person restore red tests a passing attempt edited, or approve the edit with its reason", async () => {
    const run = {
      run_id: "cod-e",
      kind: "coding",
      project_id: "shop",
      thread_id: "orc:shop",
      status: "active",
      stage: "green",
      waiting_for: "human",
      waiting_for_you: true,
      wait: {
        wait_id: "wait-green-1",
        stage_id: "green",
        kind: "escalation",
        reason_code: "red_tests_edited",
        question: "The last attempt passed the tests but changed the failing tests written first.",
        options: [{ id: "restore_red_tests" }, { id: "approve_red_edit" }, { id: "abort" }],
        questions: [],
      },
    };
    const sent = serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(run)! } });
    const choices = screen.getAllByTestId("devrun-choice");
    expect(choices.map((b) => b.dataset["choice"]).sort()).toEqual(["abort", "approve_red_edit", "restore_red_tests"]);
    const approve = choices.find((b) => b.dataset["choice"] === "approve_red_edit")!;
    expect(approve).toHaveTextContent(en["devruns.choice.approve_red_edit"]);
    // Approving needs the reason; restoring does not need words.
    expect(approve).toBeDisabled();
    expect(choices.find((b) => b.dataset["choice"] === "restore_red_tests")!).toBeEnabled();
    await userEvent.type(screen.getByTestId("devrun-note"), "AC-2 only asks for a non-empty greeting.");
    expect(approve).toBeEnabled();
    await userEvent.click(approve);
    expect(sent.filter((o) => o.op === "devruns_respond")[0]).toMatchObject({ choice: "approve_red_edit", note: "AC-2 only asks for a non-empty greeting." });
  });

  it("lets a debug hand-off send the work back to coding with a direction", async () => {
    const run = debugRun("dbg-b", "wait-hypothesize-1", {
      stage: "hypothesize",
      wait: {
        wait_id: "wait-hypothesize-1",
        stage_id: "hypothesize",
        kind: "escalation",
        reason_code: "no_root_cause",
        question: "Tamma did not confirm a root cause in 4 rounds.",
        options: [{ id: "more_info" }, { id: "back_to_coding" }, { id: "escalate" }],
        questions: [],
      },
    });
    const sent = serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(run)! } });
    const back = screen.getAllByTestId("devrun-choice").find((b) => b.dataset["choice"] === "back_to_coding")!;
    expect(back).toHaveTextContent(en["devruns.choice.back_to_coding"]);
    expect(back).toBeDisabled();
    await userEvent.type(screen.getByTestId("devrun-note"), "Lower-case the greeting.");
    await userEvent.click(back);
    expect(sent.filter((o) => o.op === "devruns_respond")[0]).toMatchObject({ choice: "back_to_coding", note: "Lower-case the greeting." });
  });

  it("asks once what to do about a program Tamma could not install: skip its checks, an alternative, or stop", async () => {
    const question = "Fixing the cause: this needs wrangler, and Tamma could not install it because a global install was refused. How should it go on: skip the checks that need wrangler, use an alternative (say which), or stop?";
    const run = {
      run_id: "dbg-w",
      kind: "debug",
      project_id: "tabby",
      thread_id: "orc:tabby",
      status: "active",
      stage: "fix",
      waiting_for: "human",
      waiting_for_you: true,
      wait: { wait_id: "wait-fix-1", stage_id: "fix", kind: "escalation", reason_code: "missing_tool", question, options: [{ id: "proceed" }, { id: "more_info" }, { id: "abort" }], questions: [] },
    };
    const sent = serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(run)! } });
    expect(screen.getByTestId("devrun-status")).toHaveTextContent(en["devruns.status.missing_tool"].replace("{name}", en["devruns.name.debug"]));
    expect(screen.getByTestId("devrun-wait-question")).toHaveTextContent("needs wrangler");
    expect(screen.getAllByTestId("devrun-choice").map((b) => b.dataset["choice"])).toEqual(["proceed", "more_info", "abort"]);
    await userEvent.click(screen.getAllByTestId("devrun-choice")[0]!);
    expect(sent.filter((o) => o.op === "devruns_respond")[0]).toMatchObject({ choice: "proceed" });
  });

  // v0.1.44 benchmark: the person confirmed `npm run lint` and the ended run's card said
  // "Lint passes: Not configured". The card says what Tamma measured with the run's lint
  // command, names it, and says "Not configured" only for a run with none.
  it.each([
    [{ lint_command: ["npm", "run", "lint"], lint_passed: true, lint_ran: true }, "devruns.yes", "npm run lint"],
    [{ lint_command: ["npm", "run", "lint"], lint_passed: false, lint_ran: true }, "devruns.no", "npm run lint"],
    [{ lint_command: ["npm", "run", "lint"], lint_passed: null, lint_ran: false }, "devruns.didNotRun", "npm run lint"],
    [{ lint_command: null, lint_passed: null, lint_ran: false }, "devruns.notConfigured", null],
  ] as const)("shows an ended coding run's lint result with its command: %o", async (lint, key, command) => {
    const run = {
      run_id: "cod-lint",
      kind: "coding",
      project_id: "gridcalc",
      thread_id: "orc:gridcalc",
      status: "completed",
      stage: "self_review",
      waiting_for: "none",
      waiting_for_you: false,
      wait: null,
      summary: { tests_written: 44, tests_failed: 40, tests_passed: true, tests_ran: true, ...lint },
    };
    serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    i18n.setExperimental(["arabic"]);
    for (const [locale, catalog] of [["en", en], ["ar", ar]] as const) {
      i18n.setLocale(locale);
      const { unmount } = render(DevRunCard, { props: { run: normalizeRun(run)! } });
      const cell = screen.getByTestId("devrun-lint-passed");
      expect(cell).toHaveTextContent(catalog[key]);
      if (command) {
        const code = screen.getByTestId("devrun-lint-command");
        expect(code).toHaveTextContent(command);
        // A command stays left-to-right in the Arabic view.
        expect(code).toHaveAttribute("dir", "ltr");
      } else expect(screen.queryByTestId("devrun-lint-command")).toBeNull();
      if (key !== "devruns.notConfigured") expect(cell).not.toHaveTextContent(catalog["devruns.notConfigured"]);
      unmount();
    }
    i18n.setLocale("en");
    i18n.setExperimental([]);
  });

  // The lint command is fixed when the run starts, so a run without one says so before it ends
  // and after it is stopped, not "Did not run".
  it.each(["active", "cancelled"] as const)("says a %s coding run with no lint command has none configured", (status) => {
    const run = {
      run_id: `cod-nolint-${status}`,
      kind: "coding",
      project_id: "gridcalc",
      thread_id: "orc:gridcalc",
      status,
      stage: "green",
      waiting_for: status === "active" ? "agent" : "none",
      waiting_for_you: false,
      wait: null,
      summary: { tests_passed: null, tests_ran: false, lint_command: null, lint_passed: null, lint_ran: false },
    };
    serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(run)! } });
    expect(screen.getByTestId("devrun-lint-passed")).toHaveTextContent(en["devruns.notConfigured"]);
    expect(screen.queryByTestId("devrun-lint-command")).toBeNull();
  });

  it("asks with what keeps happening when a stage gets the same result again and again", () => {
    const run = {
      ...debugRun("dbg-r", "wait-reproduce-2"),
      stage: "reproduce",
      wait: {
        wait_id: "wait-reproduce-2",
        stage_id: "reproduce",
        kind: "escalation",
        reason_code: "repeating",
        question: "Reproduce: the same result 3 times in a row (it did not show the repro check).",
        options: [{ id: "more_info" }, { id: "abort" }],
        questions: [],
      },
    };
    serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(run)! } });
    expect(screen.getByTestId("devrun-status")).toHaveTextContent(en["devruns.status.repeating"].replace("{name}", en["devruns.name.debug"]));
    expect(screen.getByTestId("devrun-wait-question")).toHaveTextContent("3 times in a row");
    expect(screen.getAllByTestId("devrun-choice").map((b) => b.dataset["choice"])).toEqual(["more_info", "abort"]);
  });

  it("refreshes when a finite wait deadline passes while keeping the wait answerable", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    const at = Date.now() + 60_000;
    const run = debugRun("dbg-a", "w-1", {});
    (run.wait as Record<string, unknown>)["expires_at_ms"] = at;
    const sent = serve(() => ({ ...run, hypotheses: [], experiments: [{ hypothesis_id: "h1", round: 1, prediction: "p", result: "ruled_out", evidence: "OBSERVED-CANARY" }], questions: [], documents: [{ stage: "gather", step_seq: 2, kind: "summary", sha256: sha("e"), body: "EVIDENCE-BODY" }], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(run)! } });
    await vi.waitFor(() => expect(screen.getByTestId("devrun-evidence")).toHaveTextContent("EVIDENCE-BODY"));
    expect(screen.getByTestId("devrun-experiment")).toHaveTextContent("OBSERVED-CANARY");
    expect(screen.queryByTestId("devrun-expired")).toBeNull();
    const lists = sent.filter((o) => o.op === "devruns_list").length;
    await vi.advanceTimersByTimeAsync(61_000);
    expect(sent.filter((o) => o.op === "devruns_list").length).toBeGreaterThan(lists);
    // Backend accepts late answers, so pending controls stay enabled.
    expect(screen.getByTestId("devrun-answer")).toBeEnabled();
    expect(screen.getAllByTestId("devrun-choice").every((b) => !(b as HTMLButtonElement).disabled)).toBe(true);
    vi.useRealTimers();
  });

  it("treats expires_at_ms === 0 as no deadline on DevRunCard", () => {
    const run = debugRun("dbg-zero", "w-zero", {});
    (run.wait as Record<string, unknown>)["expires_at_ms"] = 0;
    serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    const normalized = normalizeRun(run)!;
    expect(normalized.wait?.expiresAtMs).toBeNull();
    render(DevRunCard, { props: { run: normalized } });
    expect(screen.queryByTestId("devrun-expired")).toBeNull();
    expect(screen.getByTestId("devrun-answer")).toBeEnabled();
    expect(screen.getAllByTestId("devrun-choice").every((b) => !(b as HTMLButtonElement).disabled)).toBe(true);
  });

  it("keeps the 2-stage one-session pill bar during verify and after completion", async () => {
    const base = {
      run_id: "cod-single",
      kind: "coding",
      engine: "local",
      project_id: "p",
      thread_id: "t",
      status: "active",
      stage: "tdd",
      round: 1,
      waiting_for: "step",
      waiting_for_you: false,
      wait: null,
      summary: {
        single_session: true,
        tests_written: 2,
        tests_failed: 2,
        tests_passed: true,
        tests_ran: true,
        checks: [],
        debug_runs: [],
        debug_rounds: 0,
      },
      started_at_ms: 1,
      updated_at_ms: 2,
    };
    serve(() => ({ ...base, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));

    const { rerender } = render(DevRunCard, { props: { run: normalizeRun(base)! } });
    expect(screen.getAllByTestId("devrun-stage").map((el) => el.dataset["stage"])).toEqual(["tdd", "verify"]);

    await rerender({ run: normalizeRun({ ...base, stage: "verify" })! });
    expect(screen.getAllByTestId("devrun-stage").map((el) => el.dataset["stage"])).toEqual(["tdd", "verify"]);

    await rerender({ run: normalizeRun({ ...base, status: "completed", stage: "verify" })! });
    expect(screen.getAllByTestId("devrun-stage").map((el) => el.dataset["stage"])).toEqual(["tdd", "verify"]);

    // After fallback (`single_session: false`) it switches back to the 7-stage bar.
    await rerender({
      run: normalizeRun({
        ...base,
        stage: "red",
        summary: { ...base.summary, single_session: false },
      })!,
    });
    expect(screen.getAllByTestId("devrun-stage").map((el) => el.dataset["stage"])).toEqual([
      "design",
      "red",
      "green",
      "red_review",
      "refactor",
      "verify",
      "self_review",
    ]);
  });

  it("shows waiting text, Update Tamma, and Continue when refused mid-run (EN and AR)", async () => {
    const { ui } = await import("../../stores/ui.svelte");
    const { updates } = await import("../../stores/updates.svelte");
    const settingsSpy = vi.spyOn(ui, "showSettings").mockImplementation(() => {});
    const checkSpy = vi.spyOn(updates, "check").mockResolvedValue();

    const waitingRun = {
      run_id: "cod-upd-1",
      kind: "coding",
      engine: "brain",
      project_id: "shop",
      thread_id: "orc:shop",
      work_workflow_id: "wf-cod-1",
      status: "active",
      stage: "design",
      round: 0,
      waiting_for: "step",
      waiting_for_you: false,
      wait: null,
      last_error: en["tammaAi.guide.updateRequiredWaiting"],
      last_error_code: "PROTOCOL.UPDATE_REQUIRED",
      summary: {},
    };
    const sent = serve(() => ({ ...waitingRun, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));

    render(DevRunCard, { props: { run: normalizeRun(waitingRun)! } });
    const status = screen.getByTestId("devrun-status");
    expect(status).toHaveTextContent("Writing test-first — waiting for update");
    expect(status.textContent?.toLowerCase()).not.toMatch(/failed|stopped|finished/);
    const box = screen.getByTestId("devrun-update-required");
    expect(box).toHaveTextContent("Update Tamma to continue. This run is kept and goes on where it stopped.");
    expect(screen.queryByTestId("devrun-retrying")).toBeNull();
    const btn = screen.getByTestId("devrun-update-button");
    expect(btn).toHaveTextContent("Update Tamma");
    await userEvent.click(btn);
    expect(settingsSpy).toHaveBeenCalledWith("updates");
    expect(checkSpy).toHaveBeenCalled();

    await userEvent.click(screen.getByTestId("devrun-continue-button"));
    expect(sent).toContainEqual({ op: "workflow_resume", workflow_id: "wf-cod-1", wait: false });

    cleanup();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    try {
      render(DevRunCard, { props: { run: normalizeRun(waitingRun)! } });
      expect(screen.getByTestId("devrun-update-required")).toHaveTextContent(ar["tammaAi.guide.updateRequiredWaiting"]);
      expect(screen.getByTestId("devrun-update-button")).toHaveTextContent(ar["tammaAi.guide.updateButton"]);
    } finally {
      i18n.setExperimental([]);
      i18n.setLocale("en");
    }
  });

  it("shows not-available guidance and Continue on WORKFLOW.NOT_AVAILABLE", async () => {
    const unavailable = {
      run_id: "cod-unavail-1",
      kind: "coding",
      engine: "brain",
      project_id: "shop",
      thread_id: "orc:shop",
      work_workflow_id: "wf-cod-2",
      status: "active",
      stage: "design",
      round: 0,
      waiting_for: "step",
      waiting_for_you: false,
      wait: null,
      last_error: en["tammaAi.guide.notAvailable"],
      last_error_code: "WORKFLOW.NOT_AVAILABLE",
      summary: {},
    };
    const sent = serve(() => ({ ...unavailable, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(unavailable)! } });
    expect(screen.getByTestId("devrun-not-available")).toHaveTextContent(en["tammaAi.guide.notAvailable"]);
    expect(screen.queryByTestId("devrun-retrying")).toBeNull();
    await userEvent.click(screen.getByTestId("devrun-continue-button"));
    expect(sent).toContainEqual({ op: "workflow_resume", workflow_id: "wf-cod-2", wait: false });
  });

  it("passes run_id on Continue when a devrun has no parent work run", async () => {
    const standalone = {
      run_id: "cod-standalone",
      kind: "coding",
      engine: "brain",
      project_id: "shop",
      thread_id: "orc:shop",
      work_workflow_id: null,
      status: "active",
      stage: "design",
      round: 0,
      waiting_for: "step",
      waiting_for_you: false,
      wait: null,
      last_error: en["tammaAi.guide.updateRequiredWaiting"],
      last_error_code: "PROTOCOL.UPDATE_REQUIRED",
      summary: {},
    };
    const sent = serve(() => ({ ...standalone, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(standalone)! } });
    await userEvent.click(screen.getByTestId("devrun-continue-button"));
    expect(sent).toContainEqual({
      op: "devruns_resume",
      project_id: "shop",
      thread_id: "orc:shop",
      run_id: "cod-standalone",
    });
  });

  it("shows no update or retrying text on a cancelled devrun that kept last_error", () => {
    const cancelled = {
      run_id: "cod-cancel",
      kind: "coding",
      engine: "brain",
      project_id: "shop",
      thread_id: "orc:shop",
      work_workflow_id: null,
      status: "cancelled",
      stage: "design",
      round: 0,
      waiting_for: "none",
      waiting_for_you: false,
      wait: null,
      last_error: en["tammaAi.guide.updateRequiredWaiting"],
      last_error_code: "PROTOCOL.UPDATE_REQUIRED",
      summary: {},
    };
    serve(() => ({ ...cancelled, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
    render(DevRunCard, { props: { run: normalizeRun(cancelled)! } });
    expect(screen.getByTestId("devrun-status")).toHaveTextContent(en["devruns.status.coding.cancelled"]);
    expect(screen.queryByTestId("devrun-update-required")).toBeNull();
    expect(screen.queryByTestId("devrun-retrying")).toBeNull();
    expect(screen.getByTestId("devrun-card").textContent).not.toContain(en["tammaAi.guide.updateRequiredWaiting"]);
  });

  it("offers every answer Tamma AI's coding and debugging questions have, in words", () => {
    const contract = resolve(process.cwd(), "../../crates/tamma-brain-client/contracts/server-steps.v1.json");
    const { flows } = JSON.parse(readFileSync(contract, "utf8")) as { flows: { flow: string; questions: { stages: string[]; kind: string; reason_code: string; choices: string[] }[] }[] };
    const asked = flows.filter((f) => f.flow === "desktop-coding" || f.flow === "desktop-debug").flatMap((f) => f.questions);
    expect(asked.length).toBeGreaterThan(20);
    for (const q of asked) {
      const run = debugRun("dbg-q", "wait-q", {
        wait: { wait_id: "wait-q", stage_id: q.stages[0]!, kind: q.kind, reason_code: q.reason_code, question: "What now?", options: q.choices.map((id) => ({ id })), questions: [] },
      });
      serve(() => ({ ...run, hypotheses: [], experiments: [], questions: [], documents: [], children: [] }));
      const { unmount } = render(DevRunCard, { props: { run: normalizeRun(run)! } });
      const buttons = screen.getAllByTestId("devrun-choice");
      expect(buttons.map((b) => b.dataset["choice"]).sort()).toEqual(q.choices.filter((c) => c !== "answer").sort());
      const approve = buttons.find((b) => b.dataset["choice"] === "approve");
      if (approve) expect(approve).toHaveTextContent(en[q.choices.includes("skip") ? "devruns.choice.approve" : "devruns.choice.approve_action"]);
      unmount();
    }
  });
});
