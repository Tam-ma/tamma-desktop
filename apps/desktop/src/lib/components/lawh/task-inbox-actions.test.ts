import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { LawhDecision } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import RightPane from "../right/RightPane.svelte";
import StatusBar from "../status/StatusBar.svelte";
import ReadingRoom from "../views/ReadingRoom.svelte";
import DecisionCard from "./DecisionCard.svelte";

type Kind = NonNullable<LawhDecision["taskKind"]>;
const questions = [
  { questionId: "op-1", question: "Which format?", impact: "high" },
  { questionId: "op-2", question: "Which units?", impact: "high" },
];
const subjects = {
  acceptance: { kind: "document", id: "plan" },
  action: { kind: "git-commit-push" },
  clarification: { kind: "requirements", questions },
  escalation: { kind: "not_done", needs_confirmation: false },
  governance_change: {},
  peer_message: { kind: "peer_message" },
  reviewer: {},
  help: { options: [{ id: "option_1", label: "Use metric", recommended: true }] },
  test_command: { candidates: ["pnpm test"] },
  repo_confirm: { kind: "repo_confirm", host: "github.com", repo: "acme/app", project_id: "repo_confirm" },
  asked_drop: { item: "ASK-3", source: "msg-1" },
} satisfies Record<Kind, Record<string, unknown>>;

function task(kind: Kind, id: string = kind) {
  return {
    task_id: "task-" + id, project_id: id, workflow_id: "run-" + id, revision: 7,
    state: "pending", kind, subject: subjects[kind], title: id, severity: ["clarification", "escalation", "test_command"].includes(kind) ? "always_escalate" : "normal",
    ...(kind === "escalation" ? {
      summary: "Choose Check again after addressing the failed checks.",
      options: [
        { id: "request_revision", label: "Check again", recommended: true },
        { id: "reject", label: "Stop run", recommended: false },
      ],
    } : {}),
  };
}

async function load(...tasks: (Record<string, unknown> & { task_id: string })[]) {
  const responses: Record<string, unknown>[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: Record<string, unknown> };
    if (op["op"] === "task_inbox") return { tasks };
    if (op["op"] === "task_respond") {
      responses.push(op);
      return { task: { ...tasks.find(row => row.task_id === op["task_id"]), state: "resolved",
        revision: 8, response: { decision: op["response"] } } };
    }
    return {};
  });
  const decisions = await daemon.refreshTasks();
  return { decisions, responses };
}

beforeEach(() => {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  ui.setRightTab("lawh");
  ui.focusDecision = null;
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const standard = ["accept", "request_revision", "reject", "escalate"];
const buttons = {
  acceptance: standard, action: standard, clarification: ["answers", "request_revision", "reject", "escalate"],
  escalation: ["request_revision", "reject"], governance_change: ["accept", "reject"],
  peer_message: ["accept", "reject"],
  reviewer: ["accept", "retry", "reject"], help: ["option_1", "request_revision", "reject"],
  test_command: ["command", "reject"],
  repo_confirm: ["repo_yes", "repo_other", "repo_local_only", "repo_reject"],
  asked_drop: ["accept", "reject"],
} satisfies Record<Kind, string[]>;

for (const kind of Object.keys(buttons) as Kind[]) {
  it.each(buttons[kind])(`${kind} sends %s from the inbox card to the task handler`, async button => {
    const row = task(kind);
    if (kind === "clarification" && button !== "answers") row.subject = { kind: "document", questions };
    const { decisions, responses } = await load(row);
    render(DecisionCard, { decision: decisions[0]! });
    const acknowledgement = kind === "repo_confirm" ? null : screen.queryByRole("checkbox");
    if (acknowledgement) await fireEvent.click(acknowledgement);
    const expected: Record<string, unknown> = {
      op: "task_respond", task_id: row.task_id, expected_revision: 7, response: button,
    };
    if (button === "answers") {
      await fireEvent.input(screen.getByLabelText("Which units?"), { target: { value: "  Metres  " } });
      await fireEvent.input(screen.getByLabelText("Which format?"), { target: { value: " JSON " } });
      await fireEvent.click(screen.getByTestId("clarification-submit"));
      expected["response"] = "accept";
      expected["answers"] = [{ questionId: "op-1", answer: "JSON" }, { questionId: "op-2", answer: "Metres" }];
    } else if (button === "command") {
      await fireEvent.input(screen.getByTestId("test-command-input"), { target: { value: " pnpm test:unit " } });
      await fireEvent.click(screen.getByTestId("test-command-confirm"));
      expected["response"] = "accept";
      expected["feedback"] = "pnpm test:unit";
    } else if (button === "repo_yes") {
      await fireEvent.click(screen.getByTestId("repo-confirm-yes"));
      expected["response"] = "accept";
      expected["repo_choice"] = "confirm";
    } else if (button === "repo_other") {
      await fireEvent.click(screen.getByTestId("repo-confirm-other-toggle"));
      await fireEvent.input(screen.getByTestId("repo-confirm-other-input"), { target: { value: "acme/other" } });
      await fireEvent.click(screen.getByTestId("repo-confirm-other-submit"));
      expected["response"] = "accept";
      expected["repo_choice"] = "other";
      expected["repo"] = "acme/other";
    } else if (button === "repo_local_only") {
      await fireEvent.click(screen.getByTestId("repo-confirm-remember-local"));
      await fireEvent.click(screen.getByTestId("repo-confirm-local-only"));
      expected["response"] = "accept";
      expected["repo_choice"] = "local_only";
      expected["remember_local_only"] = true;
    } else if (button === "repo_reject") {
      await fireEvent.click(screen.getByTestId("repo-confirm-reject"));
      expected["response"] = "reject";
    } else {
      await fireEvent.click(screen.getByTestId("decision-option-" + button));
      if (button === "reject" || button === "request_revision") {
        expect(responses).toEqual([]);
        if (button === "request_revision") {
          await fireEvent.input(screen.getByTestId("decision-feedback"), {
            target: { value: "  Keep the original units. " },
          });
          expected["feedback"] = "Keep the original units.";
        }
        await fireEvent.click(screen.getByTestId("decision-confirm-submit"));
      }
      if (button === "option_1") Object.assign(expected, { response: "accept", choice: button });
    }
    expect(responses).toEqual([expected]);
    expect(daemon.pendingDecisions).toHaveLength(0);
  });
}

it("emphasizes Check again when the done gate recommends it", async () => {
  const { decisions } = await load(task("escalation"));
  render(DecisionCard, { decision: decisions[0]! });
  expect(screen.getByRole("button", { name: "Check again" })).toHaveClass("btn-primary");
});

it("updates all three pending lists after answering from another project's card", async () => {
  const { responses } = await load(task("action", "one"), task("acceptance", "two"));
  daemon.state.activeProjectId = "one";
  render(StatusBar);
  render(RightPane);
  render(ReadingRoom);
  const room = within(screen.getByTestId("reading-room"));
  const pane = within(screen.getByTestId("right-pane"));
  function checkCount(count: number) {
    expect(screen.getByTestId("escalation-badge")).toHaveTextContent(String(count));
    expect(room.getByRole("button", { name: /pending/i })).toHaveTextContent(String(count));
    expect(pane.queryAllByTestId("decision-required")).toHaveLength(count);
    expect(room.queryAllByTestId("decision-required")).toHaveLength(count);
  }
  checkCount(2);
  await fireEvent.click(within(pane.getByTestId("decision-task-two")).getByRole("button", { name: "Accept" }));
  expect(responses[0]).toMatchObject({ task_id: "task-two" });
  checkCount(1);
  await fireEvent.click(within(room.getByTestId("decision-task-one")).getByRole("button", { name: "Accept" }));
  checkCount(0);
  expect(room.getByTestId("reading-empty")).toBeVisible();
});

it("offers only the peer-message responses the daemon accepts after reopening the inbox", async () => {
  const { decisions } = await load({ ...task("action"), kind: "peer_message", subject: { kind: "peer_message" } });
  render(DecisionCard, { decision: decisions[0]! });
  expect(within(screen.getByTestId("decision-actions")).getAllByRole("button").map(b => b.textContent?.trim()))
    .toEqual(["Allow", "Deny"]);
});

it("preserves an escalation's offered approval on a cold inbox read", async () => {
  const { decisions } = await load({ ...task("escalation"), subject: { stage_id: "plan" } });
  render(DecisionCard, { decision: decisions[0]! });
  expect(screen.queryByRole("button", { name: "Approve and continue" })).toBeInTheDocument();
});

it("offers approval of a step that ran out of repairs only when it kept a well-formed draft", async () => {
  const exhausted = (id: string, evidence: Record<string, unknown>) => ({
    ...task("escalation", id), severity: "normal", summary: "Stage test_spec could not produce a valid test plan.",
    options: undefined, reason: "ValidationExhausted",
    subject: { kind: "lifecycle", id: "run", document_id: evidence["acceptable_document_id"] ?? null, evidence },
  });
  const { decisions } = await load(
    exhausted("kept", { can_accept: true, acceptable_document_id: "doc-1", violations: [] }),
    exhausted("malformed", { can_accept: false, violations: [] }),
    exhausted("older", { violations: [] }),
  );
  const labels = (d: LawhDecision) => {
    cleanup();
    render(DecisionCard, { decision: d });
    return within(screen.getByTestId("decision-actions")).getAllByRole("button").map(b => b.textContent?.trim());
  };
  expect(decisions.map(d => d.options.map(o => o.id))).toEqual([
    ["accept", "request_revision", "reject"],
    ["request_revision", "reject"],
    ["request_revision", "reject"],
  ]);
  expect(labels(decisions[0]!)).toContain("Approve and continue");
  for (const d of decisions.slice(1)) {
    const shown = labels(d);
    expect(shown).not.toContain("Approve and continue");
    expect(shown).toEqual(expect.arrayContaining(["Request revision", "Reject"]));
  }
});

it("sends the explicit confirmation of changed run commands through the not-done gate", async () => {
  const { decisions, responses } = await load({ ...task("escalation"),
    subject: { kind: "not_done", needs_confirmation: true },
    options: [{ id: "accept", label: "Confirm and re-check", recommended: true },
      { id: "request_revision", label: "Check again" }, { id: "reject", label: "Stop run" }],
  });
  render(DecisionCard, { decision: decisions[0]! });
  const confirm = screen.getByRole("button", { name: "Confirm and re-check" });
  expect(confirm).toBeDisabled();
  await fireEvent.click(screen.getByRole("checkbox"));
  expect(confirm).toHaveClass("btn-primary");
  await fireEvent.click(confirm);
  expect(responses).toEqual([{ op: "task_respond", task_id: "task-escalation", expected_revision: 7, response: "accept" }]);
});

it("shows no response controls for a task the daemon cancelled without a decision", async () => {
  const { decisions } = await load({ ...task("acceptance"), state: "cancelled", response: null });
  render(DecisionCard, { decision: decisions[0]! });
  expect(screen.queryByTestId("decision-actions")).toBeNull();
});

it("accepts the plan without sending text from an unsubmitted revision", async () => {
  const { decisions, responses } = await load(task("acceptance"));
  render(DecisionCard, { decision: decisions[0]! });
  await fireEvent.click(screen.getByTestId("decision-option-request_revision"));
  await fireEvent.input(screen.getByTestId("decision-feedback"), { target: { value: "Abandoned edit" } });
  await fireEvent.click(screen.getByRole("button", { name: "Accept" }));
  expect(responses).toEqual([{ op: "task_respond", expected_revision: 7, task_id: "task-acceptance", response: "accept" }]);
});

it("delivers a free-text reply to the only remaining open point as that point's answer", async () => {
  const { decisions, responses } = await load({ ...task("clarification"), subject: {
    kind: "requirements", questions: [questions[1]],
  } });
  render(DecisionCard, { decision: decisions[0]! });
  await fireEvent.click(screen.getByRole("checkbox"));
  await fireEvent.click(screen.getByRole("button", { name: "Reply in your own words" }));
  await fireEvent.input(screen.getByTestId("decision-feedback"), { target: { value: "Metres, including altitude." } });
  await fireEvent.click(screen.getByTestId("decision-confirm-submit"));
  expect(responses).toEqual([{ op: "task_respond", expected_revision: 7, task_id: "task-clarification", response: "accept",
    answers: [{ questionId: "op-2", answer: "Metres, including altitude." }] }]);
});

it.each(["plan", "review"])("sends revision feedback with the %s decision's current revision", async documentType => {
  const row = task("acceptance", documentType);
  const id = "document-" + documentType;
  const summary = "Timeout handling needs a second look.";
  applyStoredEvents(daemon.state, [{
    type: "LAWH.DECISION.PUBLISHED", seq: "1", event_id: "event", correlation_id: "run",
    recorded_at: "2026-01-02T00:00:00Z", schema_version: 1, tags: [],
    payload: { decisionId: row.task_id, projectId: row.project_id, title: row.title, source: "task", taskKind: row.kind,
      revision: row.revision, document: { id, type: documentType, body: { summary } },
      options: standard.map(option => ({ id: option, label: option, votes: 0 })) },
  }], false, []);
  const { decisions, responses } = await load({ ...row, subject: { kind: "document", id } });
  render(DecisionCard, { decision: decisions[0]! });
  expect(screen.getByTestId("decision-document")).toHaveTextContent(summary);
  const revise = screen.getByTestId("decision-option-request_revision");
  await fireEvent.click(revise);
  await fireEvent.input(screen.getByTestId("decision-feedback"), { target: { value: "Discard this draft" } });
  await fireEvent.click(screen.getByTestId("decision-confirm-cancel"));
  expect(responses).toEqual([]);
  await fireEvent.click(revise);
  expect(screen.getByTestId("decision-feedback")).toHaveValue("");
  await fireEvent.input(screen.getByTestId("decision-feedback"), { target: { value: "Verify timeout handling." } });
  await fireEvent.click(screen.getByTestId("decision-confirm-submit"));
  expect(responses).toEqual([{ op: "task_respond", task_id: "task-" + documentType, expected_revision: 7,
    response: "request_revision", feedback: "Verify timeout handling." }]);
});
