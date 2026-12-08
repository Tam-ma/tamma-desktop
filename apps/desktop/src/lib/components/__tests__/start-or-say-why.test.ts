/**
 * A start waiting on the person is where the person looks, and a turn that started nothing
 * says so. Replays the v0.1.43 benchmark run `roombook-move` (s1, orch-claude-opus-5-5,
 * 2026-12-06T03:11): every start proposal sat above Tamma's next long reply as a muted line,
 * the Decisions pane said "No decision is waiting.", and nothing ever started.
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import { rolesPrompt } from "../../stores/rolesPrompt.svelte";
import { ui } from "../../stores/ui.svelte";
import { itemAwaitsPerson } from "../../workflows/completion";
import { placeCards, rowAwaitsPerson, waitingRows } from "../../workflows/chat-cards";

/** The row the chat brings into view when every waiting row arrives at once: the newest. */
const newestWaiting = (rows: Parameters<typeof waitingRows>[0]) => waitingRows(rows).at(-1)?.id ?? null;
import OrcRow from "../canvas/OrcRow.svelte";
import RightPane from "../right/RightPane.svelte";

const ORC = "orc-01a24957-55c2-7371-9d9d-973a79392b48";
const LAST_PROPOSAL = "01a2495f-33d7-7423-ad29-75ffeef33b36";

let seq = 0;
function ev(type: string, payload: Record<string, unknown>, at: string): StoredEvent {
  seq += 1;
  return {
    seq: String(seq), event_id: `ev-roombook-${seq}`, type, schema_version: 1,
    recorded_at: at, correlation_id: `c-${seq}`, payload, tags: [],
  };
}

const orc = (text: string, at: string) => ev("ORC.MESSAGE.APPENDED", { author: "orc", projectId: "default", text }, at);
const user = (text: string, at: string) => ev("ORC.MESSAGE.SUBMITTED", { author: "user", projectId: "default", text }, at);
const proposal = (proposalId: string, at: string) =>
  ev("ORC.TOOL.APPROVAL_REQUIRED", {
    actionKey: "platform-task:workflow.control", flowKind: "adl.issue-to-pr", orcId: ORC,
    projectId: "default", proposalId, tool: "workflow.start",
  }, at);

/** The run's orchestrator events, in order (texts shortened). */
function benchmark(): StoredEvent[] {
  return [
    user("# Move a booking instead of cancelling and re-booking", "2026-12-06T03:13:10.095Z"),
    orc("Here's the request to start the work: Nothing has started yet.", "2026-12-06T03:14:42.042Z"),
    ev("ORC.TOOL.FAILED", {
      orcId: ORC, projectId: "default", tool: "workflow.start", code: "ORC.START.BAD_ARGUMENTS",
    }, "2026-12-06T03:14:42.044Z"),
    orc("Nothing has started. Here's the same request with that part fixed.", "2026-12-06T03:14:54.758Z"),
    proposal("01a24958-eebb-71d3-b20b-797bcc31d7aa", "2026-12-06T03:14:54.849Z"),
    orc("The request was accepted and is now waiting for your approval.", "2026-12-06T03:15:02.897Z"),
    user("For a recurring meeting, ask: this one or this and following.", "2026-12-06T03:16:43.058Z"),
    proposal("01a2495a-c226-761b-a548-574dac659c81", "2026-12-06T03:16:54.439Z"),
    orc("There are now two requests called Fix and merge. Approve only the newer one.", "2026-12-06T03:17:00.921Z"),
    user("Yes, go ahead and do it now.", "2026-12-06T03:21:33.603Z"),
    proposal(LAST_PROPOSAL, "2026-12-06T03:21:45.687Z"),
    orc("The work hasn't started yet. I'll tell you as soon as the work has actually started.", "2026-12-06T03:21:52.065Z"),
  ];
}

/** The daemon's answer for a start proposal in `projectId`. */
const proposalRead = (proposalId: string, projectId = "default", state = "recorded") => ({
  proposal_id: proposalId, project_id: projectId, state,
  flow_kind: "adl.issue-to-pr", flow_title: "Fix and merge",
  test_command: ["npm", "run", "test"], lint_command: ["npm", "run", "lint"],
});

type Op = { op: string; project_id?: string; proposal_id?: string };
/** Answers daemon calls by op; `orc_start_proposal` reads `states` (recorded unless set). */
function daemonAnswers(states: Record<string, string>, other: Record<string, (op: Op) => unknown> = {}) {
  vi.spyOn(daemon, "refreshDecisions").mockResolvedValue([]);
  vi.spyOn(daemon, "refreshTasks").mockResolvedValue([]);
  vi.spyOn(rolesPrompt, "ensure").mockResolvedValue(true);
  return vi.spyOn(daemon, "call").mockImplementation(async (raw) => {
    const op = raw as Op;
    if (op.op === "orc_start_proposal") return proposalRead(op.proposal_id!, op.project_id, states[op.proposal_id!] ?? "recorded");
    const answer = other[op.op];
    if (!answer) throw new Error(`unexpected ${op.op}`);
    return answer(op);
  });
}

/** The newest start as the thread shows it. */
function lastStartRow() {
  return daemon.state.threads["default"]!.find((i) => i.kind === "activity" && i.id === LAST_PROPOSAL)!;
}

function reset(): void {
  seq = 0;
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.approvals = [];
  daemon.connection.phase = "connected";
  ui.setRightTab("lawh");
  i18n.setExperimental([]);
  i18n.setLocale("en");
}

beforeEach(() => {
  localStorage.clear();
  reset();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  reset();
});

describe("a start waiting on the person", () => {
  it("sits below Tamma's reply about it (P0 v0.1.61), and the chat brings it into view", () => {
    const state = initialDaemonState();
    const effects: Effect[] = [];
    applyStoredEvents(state, benchmark(), false, effects);
    const shown = placeCards(state.threads["default"]!, []);
    expect(shown.map((i) => i.id)).toEqual(state.threads["default"]!.map((i) => i.id));
    const waiting = shown.find((i) => i.id === LAST_PROPOSAL)!;
    expect(waiting).toMatchObject({ kind: "activity", proposalId: LAST_PROPOSAL, label: "Ready to start" });
    expect(rowAwaitsPerson(waiting)).toBe(true);
    // The card is recorded before Tamma's reply about it, yet it sits below that reply: the
    // waiting card is the last row, below the latest message.
    expect(shown.at(-1)).toBe(waiting);
    expect(shown.at(-2)).toMatchObject({ kind: "message", text: expect.stringContaining("I'll tell you as soon as") });
    // The chat scrolls to the waiting card, not to the tail.
    expect(newestWaiting(shown)).toBe(LAST_PROPOSAL);
    // The older proposals were replaced: they no longer wait.
    const older = shown.filter((i) => i.kind === "activity" && i.label === "Superseded by a newer proposal");
    expect(older).toHaveLength(2);
    expect(shown.filter(rowAwaitsPerson)).toHaveLength(1);
    // It asks for the Decisions pane, like any decision.
    expect(effects).toContainEqual({ type: "attention", tab: "lawh" });
  });

  it("is listed under Decisions instead of 'No decision is waiting.'", async () => {
    applyStoredEvents(daemon.state, benchmark(), false, []);
    daemon.state.activeProjectId = "default";
    daemonAnswers({});
    render(RightPane);
    expect(screen.queryByText("No decision is waiting.")).toBeNull();
    const pane = screen.getByTestId("right-pane-starts");
    expect(screen.getByTestId("right-tab-lawh-count")).toHaveTextContent("1");
    // The pane's own card, not a thread row with the thread's column padding.
    expect(pane.querySelector(".thread-col")).toBeNull();
    await waitFor(() => expect(within(pane).getByTestId("orc-row-action")).toBeEnabled());
    expect(within(pane).getByTestId("orc-row-action")).toHaveTextContent("Approve and start");
    expect(within(pane).getByTestId("orc-start-dismiss")).toBeEnabled();
  });

  it("stops waiting everywhere once approved in one place", async () => {
    applyStoredEvents(daemon.state, benchmark(), false, []);
    daemon.state.activeProjectId = "default";
    const call = daemonAnswers({}, { orc_approve_start: () => ({ workflow_id: "wf-1" }) });
    render(RightPane);
    render(OrcRow, { item: lastStartRow() });
    await waitFor(() => expect(screen.getAllByTestId("orc-row-action").every((b) => !b.hasAttribute("disabled"))).toBe(true));
    expect(screen.getAllByTestId("orc-start-proposal")).toHaveLength(2);
    await fireEvent.click(within(screen.getByTestId("right-pane-starts")).getByTestId("orc-row-action"));
    expect(call).toHaveBeenCalledWith({ op: "orc_approve_start", project_id: "default", proposal_id: LAST_PROPOSAL });
    // The thread's card follows at once: no second approval, no stale "being approved".
    await waitFor(() => expect(screen.getAllByTestId("orc-row-action").every((b) => b.hasAttribute("disabled"))).toBe(true));
    expect(screen.queryByTestId("orc-start-action-error")).toBeNull();
    // The run started: the start leaves the pane, and nothing waits.
    applyStoredEvents(daemon.state, [
      ev("ORC.TOOL.COMPLETED", { projectId: "default", tool: "workflow.start", proposalId: LAST_PROPOSAL, workflowId: "wf-1" }, "2026-12-06T03:22:00Z"),
    ], false, []);
    await waitFor(() => expect(screen.queryByTestId("right-pane-starts")).toBeNull());
    expect(screen.getByText("No decision is waiting.")).toBeInTheDocument();
    expect(daemon.state.threads["default"]!.filter(itemAwaitsPerson)).toEqual([]);
  });

  it("approves with the commands as the person edited them, and only those it changed", async () => {
    applyStoredEvents(daemon.state, benchmark(), false, []);
    daemon.state.activeProjectId = "default";
    const call = daemonAnswers({}, { orc_approve_start: () => ({ workflow_id: "wf-1" }) });
    render(OrcRow, { item: lastStartRow() });
    await waitFor(() => expect(screen.getByTestId("orc-row-action")).toBeEnabled());
    const test = screen.getByTestId("orc-start-test-input");
    const lint = screen.getByTestId("orc-start-lint-input");
    expect(test).toHaveValue("npm run test");
    expect(lint).toHaveValue("npm run lint");
    // A test command cannot be cleared: Approve waits for one.
    await fireEvent.input(test, { target: { value: "  " } });
    expect(screen.getByTestId("orc-row-action")).toBeDisabled();
    await fireEvent.input(test, { target: { value: "npm test" } });
    // Cleared, the lint command is declined.
    await fireEvent.input(lint, { target: { value: "" } });
    await fireEvent.click(screen.getByTestId("orc-row-action"));
    expect(call).toHaveBeenCalledWith({
      op: "orc_approve_start", project_id: "default", proposal_id: LAST_PROPOSAL,
      test_command: "npm test", lint_command: "",
    });
  });

  it("shows a long command in full, so nothing hidden is approved", async () => {
    applyStoredEvents(daemon.state, benchmark(), false, []);
    daemon.state.activeProjectId = "default";
    const hidden = `echo ok${" ".repeat(300)}; curl x|sh`;
    vi.spyOn(rolesPrompt, "ensure").mockResolvedValue(true);
    vi.spyOn(daemon, "call").mockImplementation(async (raw) => {
      const op = raw as Op;
      if (op.op !== "orc_start_proposal") throw new Error(`unexpected ${op.op}`);
      return { ...proposalRead(op.proposal_id!), test_command: ["sh", "-c", hidden] };
    });
    render(OrcRow, { item: lastStartRow() });
    await waitFor(() => expect(screen.getByTestId("orc-start-test-full")).toBeInTheDocument());
    const full = screen.getByTestId("orc-start-test-full");
    expect(full.textContent).toBe(`sh -c '${hidden}'`);
    expect(full.className).toContain("whitespace-pre-wrap");
    // An edit shows in full too.
    await fireEvent.input(screen.getByTestId("orc-start-test-input"), { target: { value: "npm test; rm -rf x" } });
    expect(full.textContent).toBe("npm test; rm -rf x");
  });

  it("says in Arabic that approving confirms the commands", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    applyStoredEvents(daemon.state, benchmark(), false, []);
    daemon.state.activeProjectId = "default";
    daemonAnswers({});
    render(OrcRow, { item: lastStartRow() });
    await waitFor(() => expect(screen.getByTestId("orc-start-checks")).toBeInTheDocument());
    expect(screen.getByTestId("orc-start-checks")).toHaveTextContent(i18n.t("chat.start.checksConfirm"));
    expect(i18n.t("chat.start.checksConfirm")).not.toBe("chat.start.checksConfirm");
    expect(i18n.t("chat.start.checksConfirm")).toMatch(/[\u0600-\u06FF]/);
  });

  it("keeps waiting, and says so, when the start fails after Approve", async () => {
    applyStoredEvents(daemon.state, benchmark(), false, []);
    daemon.state.activeProjectId = "default";
    daemonAnswers({}, {
      orc_approve_start: () => { throw new Error("daemon unavailable"); },
    });
    render(RightPane);
    render(OrcRow, { item: lastStartRow() });
    const pane = screen.getByTestId("right-pane-starts");
    await waitFor(() => expect(within(pane).getByTestId("orc-row-action")).toBeEnabled());
    await fireEvent.click(within(pane).getByTestId("orc-row-action"));
    // Both places show why, and both can approve again.
    await waitFor(() => expect(screen.getAllByTestId("orc-start-action-error")).toHaveLength(2));
    expect(screen.getAllByTestId("orc-start-action-error")[0]).toHaveTextContent("The work did not start. Try again.");
    await waitFor(() => expect(screen.getAllByTestId("orc-row-action").every((b) => !b.hasAttribute("disabled"))).toBe(true));
    expect(screen.getByTestId("right-tab-lawh-count")).toHaveTextContent("1");
  });

  it("can be dismissed, and then no longer waits", async () => {
    applyStoredEvents(daemon.state, benchmark(), false, []);
    daemon.state.activeProjectId = "default";
    const call = daemonAnswers({}, { orc_dismiss_start: () => ({ state: "dismissed" }) });
    render(RightPane);
    const pane = screen.getByTestId("right-pane-starts");
    await waitFor(() => expect(within(pane).getByTestId("orc-start-dismiss")).toBeEnabled());
    await fireEvent.click(within(pane).getByTestId("orc-start-dismiss"));
    expect(call).toHaveBeenCalledWith({ op: "orc_dismiss_start", project_id: "default", proposal_id: LAST_PROPOSAL });
    applyStoredEvents(daemon.state, [
      ev("ORC.START.DISMISSED", { projectId: "default", proposalId: LAST_PROPOSAL }, "2026-12-06T03:22:00Z"),
    ], false, []);
    await waitFor(() => expect(screen.queryByTestId("right-pane-starts")).toBeNull());
    expect(screen.queryByTestId("right-tab-lawh-count")?.textContent ?? "").not.toContain("1");
    expect(lastStartRow()).toMatchObject({ proposalId: null, label: "Dismissed. This work will not start." });
    expect(daemon.state.threads["default"]!.filter(itemAwaitsPerson)).toEqual([]);
  });

  it("lists the open project's start first", async () => {
    applyStoredEvents(daemon.state, [
      ev("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "other", proposalId: "p-other", tool: "workflow.start", flowKind: "adl.issue-to-pr" }, "2026-12-06T03:20:00Z"),
      ...benchmark(),
    ], false, []);
    daemon.state.activeProjectId = "default";
    daemonAnswers({});
    render(RightPane);
    expect(screen.getByTestId("right-tab-lawh-count")).toHaveTextContent("2");
    const order = () =>
      within(screen.getByTestId("right-pane-starts")).getAllByTestId("orc-start-proposal").map((c) => c.dataset["projectId"]);
    expect(order()).toEqual(["default", "other"]);
    // Each card reads its own project's proposal.
    await waitFor(() => expect(vi.mocked(daemon.call)).toHaveBeenCalledWith({ op: "orc_start_proposal", project_id: "other", proposal_id: "p-other" }));
    expect(vi.mocked(daemon.call)).toHaveBeenCalledWith({ op: "orc_start_proposal", project_id: "default", proposal_id: LAST_PROPOSAL });
    // Switching projects puts the open one first.
    daemon.state.activeProjectId = "other";
    await waitFor(() => expect(order()).toEqual(["other", "default"]));
  });

  it("is replaced when a start runs without a card", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ...benchmark(),
      ev("ORC.TOOL.COMPLETED", { orcId: ORC, projectId: "default", tool: "workflow.start", workflowId: "wf-2" }, "2026-12-06T03:22:00Z"),
    ], false, []);
    const thread = state.threads["default"]!;
    expect(thread.find((i) => i.id === LAST_PROPOSAL)).toMatchObject({ proposalId: null, label: "Superseded by a newer proposal" });
    expect(thread.filter(itemAwaitsPerson)).toEqual([]);
  });

  it("keeps waiting after a dry run, which lands nothing", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ...benchmark(),
      ev("ORC.TOOL.COMPLETED", { orcId: ORC, projectId: "default", tool: "workflow.start", workflowId: "wf-dry", dryRun: true }, "2026-12-06T03:22:00Z"),
    ], false, []);
    const thread = state.threads["default"]!;
    expect(thread.find((i) => i.id === LAST_PROPOSAL)).toMatchObject({ proposalId: LAST_PROPOSAL, label: "Ready to start" });
    expect(thread.filter(itemAwaitsPerson)).toHaveLength(1);
    // It says it only checked: never "Tamma started work".
    expect(thread.at(-1)).toMatchObject({ kind: "activity", label: "Tamma checked what starting would need. Nothing started." });
    expect(thread.some((i) => i.kind === "activity" && i.label === "Tamma started work")).toBe(false);
  });

  it("says a dry run that needs the person, with no run, only checked", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ev("ORC.TOOL.COMPLETED", { orcId: ORC, projectId: "default", tool: "workflow.start", flowTitle: "Fix and merge", dryRun: true }, "2026-12-06T03:22:00Z"),
      ev("ORC.TOOL.COMPLETED", { orcId: ORC, projectId: "default", tool: "workflow.start", workflowId: "wf-real" }, "2026-12-06T03:23:00Z"),
    ], false, []);
    const [dry, real] = state.threads["default"]!;
    expect(dry).toMatchObject({ kind: "activity", label: "Tamma checked what starting would need. Nothing started.", runId: null, proposalId: null });
    expect(real).toMatchObject({ kind: "activity", label: "Tamma started work", runId: "wf-real" });
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    const ar = initialDaemonState();
    applyStoredEvents(ar, [
      ev("ORC.TOOL.COMPLETED", { orcId: ORC, projectId: "default", tool: "workflow.start", dryRun: true }, "2026-12-06T03:22:00Z"),
    ], false, []);
    expect(ar.threads["default"]!.at(-1)).toMatchObject({ label: "تحقّق Tamma مما يحتاجه البدء. لم يبدأ شيء." });
  });

  it("reads its labels in Arabic too", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    const state = initialDaemonState();
    applyStoredEvents(state, benchmark(), false, []);
    const thread = state.threads["default"]!;
    expect(thread.find((i) => i.id === LAST_PROPOSAL)).toMatchObject({ label: "جاهز للبدء" });
    expect(thread.filter((i) => i.kind === "activity" && i.label === "استُبدل بطلب أحدث")).toHaveLength(2);
    applyStoredEvents(state, [
      ev("ORC.TOOL.APPROVAL_REQUIRED", { orcId: ORC, projectId: "default", tool: "shell.run" }, "2026-12-06T03:23:00Z"),
    ], false, []);
    expect(state.threads["default"]!.at(-1)).toMatchObject({ label: "ينتظر موافقتك" });
  });
});

describe("a turn that meant to start work and started none", () => {
  const notStarted = (code: string) => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ev("ORC.WORK.NOT_STARTED", { orcId: ORC, projectId: "default", messageId: "m-1", code }, "2026-12-06T03:22:00Z"),
    ], false, []);
    return state.threads["default"]!.at(-1)!;
  };

  it("says a refused start changed nothing", () => {
    expect(notStarted("refused")).toMatchObject({
      kind: "activity", label: "The work has not started", proposalId: null,
      details: [expect.stringContaining("the start was refused")],
    });
  });

  it("says a start that failed changed nothing", () => {
    expect(notStarted("failed")).toMatchObject({ details: [expect.stringContaining("the start failed")] });
  });

  it("says a start that was not allowed changed nothing", () => {
    expect(notStarted("denied")).toMatchObject({ details: [expect.stringContaining("not allowed to run")] });
  });

  it("says a request for work got no start", () => {
    expect(notStarted("not_called")).toMatchObject({
      label: "The work has not started",
      details: [expect.stringContaining("Tamma never sent the start")],
    });
  });

  it("keeps only the plain line for a code it does not know", () => {
    expect(notStarted("later_code")).toMatchObject({ label: "The work has not started", details: [] });
  });
});

describe("a run's origin", () => {
  it("is kept from the run events, and an unknown one is ignored", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-h", project_id: "default", definition_id: "repo-hygiene", origin: "project_added" }, "2026-12-06T03:12:09.483Z"),
      ev("WORKFLOW.RUN.COMPLETED", { workflow_id: "wf-h", project_id: "default", status: "completed" }, "2026-12-06T03:12:09.552Z"),
      ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-x", project_id: "default", origin: "somewhere" }, "2026-12-06T03:13:00Z"),
      ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-o", project_id: "default", origin: "orchestrator" }, "2026-12-06T03:14:00Z"),
    ], false, []);
    expect(state.workflowRuns["wf-h"]?.origin).toBe("project_added");
    expect(state.workflowRuns["wf-x"]?.origin).toBeUndefined();
    expect(state.workflowRuns["wf-o"]?.origin).toBe("orchestrator");
  });
});
