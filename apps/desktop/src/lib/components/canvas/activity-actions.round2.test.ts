import { catalogFromAccounts } from "../../chat/model-picker";
import { usage } from "../../stores/usage.svelte";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { readEscalation } from "../../lawh/escalation";
import { normalizeLawhDecision } from "../../lawh/decisions";
import ComposerModelPicker from "./ComposerModelPicker.svelte";
import OrcRow from "./OrcRow.svelte";

afterEach(() => {
  cleanup();
  usage.snapshot = null;
  vi.restoreAllMocks();
  ui.focusDecision = null;
});
it("loads the clicked workflow's current stages, and shows a failed follow-up request", async () => {
  const call = vi
    .spyOn(daemon, "call")
    .mockResolvedValueOnce({
      status: "running",
      stages: [
        { stage_id: "design", state: "completed" },
        { stage_id: "review", state: "in_progress" },
      ],
    })
    .mockRejectedValue(new Error("Status read unavailable"));
  render(OrcRow, {
    item: {
      kind: "activity",
      id: "row",
      at: 1,
      label: "Run",
      projectId: "project",
      details: [],
      proposalId: null,
      runId: "wf",
    },
  });
  await fireEvent.click(screen.getByTestId("orc-row-action"));
  expect(call).toHaveBeenCalledExactlyOnceWith({ op: "workflow_status", workflow_id: "wf" });
  expect(screen.getByText(/design ·/)).toHaveTextContent(/review ·/);
  await fireEvent.click(screen.getByTestId("orc-row-action"));
  expect(screen.queryByText(/design ·/)).toBeNull();
  expect(screen.getByTestId("orc-row-action")).toBeEnabled();
});
it("opens the decision referenced by an escalation row and shows its outstanding question", async () => {
  Object.assign(daemon.state, initialDaemonState());
  const decision = normalizeLawhDecision({ decisionId: "gate" })!;
  const escalation = readEscalation("Gate", { question: "Which scope should we use?" });
  daemon.state.decisions = [{ ...decision, escalation }];
  render(OrcRow, {
    item: { kind: "decision", id: "row", at: 1, severity: "always_escalate", decisionId: "gate", title: "Gate" },
  });
  expect(screen.getByText("Which scope should we use?")).toBeVisible();
  await fireEvent.click(screen.getByTestId("orc-row-review"));
  expect(ui.focusDecision).toBe("gate");
  expect(ui.rightTab).toBe("lawh");
});

it("shows the workflow’s recorded wait and offers retry only for its active account", async () => {
  const account = {
    id: "pool",
    label: "Team pool",
    provider: "local",
    plan: "",
    authProfile: "",
    environment: "local",
    status: "exhausted",
    windows: [],
    credits: [],
    stale: false,
    unavailable: false,
    checkedAt: null,
    limit: {
      state: "out" as const,
      usedPct: null,
      window: null,
      resetsAt: null,
      source: "unknown" as const,
      checkedAt: null,
      stale: false,
      canAutoCheck: false,
    },
  };
  usage.snapshot = [
    account,
    { ...account, id: "disabled", checkEnabled: false },
    { ...account, id: "removed", status: "removed" },
  ];
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.workflowRuns["wf"] = {
    workflowId: "wf",
    projectId: "repo",
    definitionId: null,
    issueId: null,
    status: "waiting",
    currentStageId: null,
    stages: {},
    updatedAt: 1,
    waitingForLimits: {
      accounts: ["Original label"],
      accountIds: ["pool", "disabled", "removed", "missing"],
      resumesAt: null,
    },
  };
  render(OrcRow, {
    item: {
      id: "row",
      kind: "activity",
      projectId: "repo",
      label: "Build",
      proposalId: null,
      runId: "wf",
      at: 1,
      details: [],
    },
  });
  expect(screen.getByTestId("run-waiting-limits")).toHaveTextContent("Original label");
  expect(screen.getByTestId("try-again")).toHaveAccessibleName(/Team pool/);
  usage.snapshot = null;
});

it("offers an account retry in the model picker when there is no reset time or automatic check", async () => {
  usage.snapshot = [
    {
      id: "team",
      label: "Team account",
      provider: "local",
      plan: "",
      authProfile: "",
      environment: "local",
      status: "exhausted",
      windows: [],
      credits: [],
      stale: false,
      unavailable: false,
      checkedAt: null,
      limit: {
        state: "out",
        usedPct: 100,
        window: null,
        resetsAt: null,
        source: "unknown",
        checkedAt: null,
        stale: false,
        canAutoCheck: false,
      },
    },
  ];
  vi.spyOn(daemon, "loadChatProvider").mockRejectedValue(new Error("Discovery unavailable"));
  vi.spyOn(usage, "refresh").mockResolvedValue(undefined);
  const request = vi.spyOn(daemon, "request").mockResolvedValue({ status: "back" });
  render(ComposerModelPicker, { projectId: "repo", fallbackLabel: "Project default" });
  await fireEvent.click(screen.getByTestId("composer-provider"));
  expect(await screen.findByTestId("work-resumes")).toHaveTextContent("Team account can't tell us");
  await fireEvent.click(screen.getByRole("button", { name: "Try again: Team account" }));
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "limits_try_again", instance_id: "team" } });
  expect(await screen.findByTestId("try-again-result")).toHaveTextContent("Available again");
});

it.each([
  ["cancelled", "Reply stopped."],
  ["provider_turn.no_ready_provider", "Sign in to a coding tool"],
  ["weaker_model_only", "Only a much weaker model is left"],
  ["context_too_small", "longer than any available model can read"],
  ["provider_disconnected", "Check your provider connection"],
])("shows actionable status copy for a streaming reply that ends with %s", (failure, copy) => {
  render(OrcRow, {
    item: {
      kind: "message",
      id: "reply",
      role: "orc",
      author: "orc",
      text: "internal detail",
      streaming: true,
      failure,
      at: 1,
    },
  });
  expect(screen.getByRole("article")).toHaveTextContent(copy!);
  expect(screen.getByRole("article")).not.toHaveTextContent("internal detail");
});

it("shows a signed-out model as unavailable and preserves the existing project selection", async () => {
  vi.spyOn(daemon, "loadChatProvider").mockResolvedValue(null);
  daemon.modelCatalog = catalogFromAccounts({
    accounts: [{ instance_id: "signed-out", display_name: "Team", state: "auth_required", models: ["model-b"] }],
  });
  ui.setChatPick("repo", null);
  try {
    render(ComposerModelPicker, { projectId: "repo", fallbackLabel: "Project default" });
    await fireEvent.click(screen.getByTestId("composer-provider"));
    const row = await screen.findByTestId("model-picker-model");
    expect(row).toHaveTextContent("Not available now");
    expect(row).toHaveAttribute("aria-disabled", "true");
    await fireEvent.click(row);
    expect(ui.chatPickFor("repo")).toBeNull();
    expect(screen.getByTestId("model-picker")).toBeVisible();
  } finally {
    daemon.modelCatalog = [];
  }
});

it("says why work waits for a flow store flow, and only lets the person cancel it", async () => {
  const call = vi.spyOn(daemon, "call").mockResolvedValue({ workflow_id: "wf", status: "cancelled" });
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.workflowRuns["wf"] = {
    workflowId: "wf",
    projectId: "repo",
    definitionId: null,
    issueId: null,
    status: "waiting",
    currentStageId: null,
    stages: {},
    updatedAt: 1,
    waitingForFlow: { run: "coding", store: "unreadable" },
  };
  const item = { id: "row", kind: "activity" as const, projectId: "repo", label: "Build", proposalId: null, runId: "wf", at: 1, details: [] };
  const { unmount } = render(OrcRow, { item });
  expect(screen.getByTestId("run-waiting-flow")).toHaveTextContent(
    "Tamma can't read its flow store right now, so it can't tell whether this work may go on yet. Your request is kept, and Tamma keeps trying",
  );
  await fireEvent.click(screen.getByTestId("run-waiting-flow-cancel"));
  expect(call).toHaveBeenCalledWith({ op: "workflow_cancel", workflow_id: "wf" });
  unmount();

  // A store address that can't be used: never "keeps trying", it says what would end it.
  for (const [store, says] of [
    ["address", "The flow store address Tamma was started with can't be used"],
    ["client", "Tamma couldn't set up its connection to the flow store"],
  ] as const) {
    daemon.state.workflowRuns["wf"] = { ...daemon.state.workflowRuns["wf"]!, waitingForFlow: { run: "coding", store } };
    const shown = render(OrcRow, { item });
    expect(screen.getByTestId("run-waiting-flow")).toHaveTextContent(says);
    expect(screen.getByTestId("run-waiting-flow")).not.toHaveTextContent("keeps trying");
    expect(screen.getByTestId("run-waiting-flow-cancel")).toBeInTheDocument();
    shown.unmount();
  }

  // A switch the store wrote that can't be read: said so, after the run it waits to start, and
  // never "switched off" (#1116, main's ruling). A reason this app does not know is neutral.
  for (const [run, store, says] of [
    ["coding", "switch", "Tamma can't read whether coding is switched on in its flow store at the moment. Your request is kept: it goes on by itself once the flow store says coding is on."],
    ["debug", "switch", "Tamma can't read whether debugging is switched on in its flow store at the moment. Your request is kept: it goes on by itself once the flow store says debugging is on."],
    ["coding", "other", "This work is waiting for Tamma's flow store. Your request is kept: it goes on by itself once the store allows it."],
  ] as const) {
    daemon.state.workflowRuns["wf"] = { ...daemon.state.workflowRuns["wf"]!, waitingForFlow: { run, store } };
    const shown = render(OrcRow, { item });
    expect(screen.getByTestId("run-waiting-flow")).toHaveTextContent(says);
    expect(screen.getByTestId("run-waiting-flow")).not.toHaveTextContent("switched off");
    expect(screen.getByTestId("run-waiting-flow-cancel")).toBeInTheDocument();
    shown.unmount();
  }

  daemon.state.workflowRuns["wf"] = { ...daemon.state.workflowRuns["wf"]!, waitingForFlow: { run: "debug" } };
  render(OrcRow, { item });
  expect(screen.getByTestId("run-waiting-flow")).toHaveTextContent("Debugging is switched off in Tamma's flow store at the moment.");
  cleanup();

  // Running again: no waiting-for-flow line, and the active-run Stop button cancels the run.
  call.mockClear();
  daemon.state.workflowRuns["wf"] = { ...daemon.state.workflowRuns["wf"]!, status: "running" };
  render(OrcRow, { item });
  expect(screen.queryByTestId("run-waiting-flow")).toBeNull();
  await fireEvent.click(screen.getByTestId("activity-run-stop"));
  expect(call).toHaveBeenCalledWith({ op: "workflow_cancel", workflow_id: "wf" });
});
