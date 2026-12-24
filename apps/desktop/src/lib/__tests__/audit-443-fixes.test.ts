import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import ActivityReplay from "../activity/ActivityReplay.svelte";
import PreferencesView from "../components/prefs/PreferencesView.svelte";
import CliInstallPanel from "../components/settings/CliInstallPanel.svelte";
import PromptsPanel from "../components/settings/PromptsPanel.svelte";
import NewWorkflowConfirm from "../components/shell/NewWorkflowConfirm.svelte";
import { fromToml } from "../config/studio";
import type { LawhDecision } from "../ipc/types";
import { appendChatTurnEvents, streamToOrcItems } from "../stores/chat-stream";
import { DaemonStore, daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import { ui } from "../stores/ui.svelte";

function deferredReply() {
  let resolve!: (value: unknown) => void;
  const promise = new Promise<unknown>(finish => { resolve = finish; });
  return { promise, resolve };
}

afterEach(() => {
  cleanup();
  daemon.state = initialDaemonState();
  daemon.connection.phase = "idle";
  daemon.connection.native = false;
  ui.pendingNewWorkflow = null;
  ui.drafts = {};
  ui.notice = null;
});

it("preserves the confirmed answer when an earlier document read finishes", async () => {
  const store = new DaemonStore();
  const card: LawhDecision = {
    id: "task-review", projectId: "project", title: "Review", summary: "", url: "", at: 1,
    status: "pending", severity: "normal", options: [], lockedOption: null, myVote: null,
    source: "task", taskRevision: 4, documentId: "doc",
  };
  store.state.decisions = [card];
  const document = deferredReply();
  vi.spyOn(store, "request").mockReturnValueOnce(document.promise)
    .mockResolvedValueOnce({ task: { task_id: "task-review", project_id: "project", kind: "acceptance", state: "resolved", revision: 5, response: { decision: "accept" } } });

  const reading = store.loadDecisionDocument(card.id);
  expect(await store.answerDecision(card.id, "accept")).toMatchObject({ state: "committed", settled: true });
  document.resolve({ envelope: { body: { title: "Review" } } });
  await reading;

  expect(store.state.decisions[0]).toMatchObject({
    status: "decided", taskRevision: 5, lockedOption: "accept", documentBody: { title: "Review" },
  });
});

it("leaves the running tool alone when a completion names an unknown call", () => {
  const stream = appendChatTurnEvents(undefined, "turn", 2, [
    { type: "tool_call_started", seq: 1, callId: "active", toolName: "List", text: null },
    { type: "tool_call_completed", seq: 2, callId: "unknown", text: null },
  ], 1);
  expect(streamToOrcItems("project", stream)).toMatchObject([{ label: "List…" }]);

  const completed = appendChatTurnEvents(stream, "next", 1, [
    { type: "tool_call_completed", seq: 1, callId: "active", text: null },
  ]);
  expect(streamToOrcItems("project", completed)).toMatchObject([{ label: "List" }]);
});

describe("prompt library replies", () => {
  const prompt = {
    role: "release_engineer", action: "review-release", source: "builtin", stages: ["release"],
  };

  it("keeps the selected project library when a previous scope replies late", async () => {
    daemon.state.projects = [{
      registered: true, id: "project", repoPath: "/work/example", name: "Example", scratch: false,
      branch: null, pr: null, status: "idle", currentTask: "", activeSubThreads: 0,
      pendingDecisions: 0, completed: false,
    }];
    const previous = deferredReply();
    vi.spyOn(daemon, "call").mockImplementation(async op =>
      op.op === "config_prompts" && op.repo_path
        ? { prompts: [{ ...prompt, action: "project-action" }] }
        : previous.promise,
    );

    render(PromptsPanel);
    await fireEvent.change(screen.getByTestId("prompts-project"), { target: { value: "/work/example" } });
    await screen.findByText("project-action");
    previous.resolve({ prompts: [prompt] });
    await previous.promise;
    await tick();
    await tick();

    expect(screen.getByTestId("prompt-row")).toHaveAttribute("data-prompt", "release_engineer/project-action");
  });

  it("keeps a draft editable and shows an error when a save returns no prompt", async () => {
    vi.spyOn(daemon, "call")
      .mockResolvedValueOnce({ prompts: [prompt] })
      .mockResolvedValueOnce({ ...prompt, body: "Original" })
      .mockResolvedValueOnce(null);
    render(PromptsPanel);
    await fireEvent.click(await screen.findByTestId("prompt-edit"));
    await fireEvent.input(await screen.findByRole("textbox"), { target: { value: "Revised" } });
    await fireEvent.click(screen.getByTestId("prompt-save"));

    expect(screen.getByRole("textbox")).toHaveValue("Revised");
    expect(screen.getByTestId("prompt-save")).toBeEnabled();
    expect(screen.getByRole("alert")).toHaveTextContent("Could not save this setting.");
    expect(screen.queryByRole("status")).toBeNull();
  });
});

it("shows why the initial CLI status check failed", async () => {
  vi.spyOn(daemon, "request").mockImplementation(async command => {
    if (command === "detect_system_tools") return [];
    throw new Error("Status unavailable");
  });

  render(CliInstallPanel);
  expect(await screen.findByRole("alert")).toHaveTextContent("Status unavailable");
  expect(screen.queryByText("Checking command-line tool…")).toBeNull();
});

it("clears the outcome chip while the newly selected replay step loads", async () => {
  const step = {
    seq: 1, id: "one", title: "First step", at: "2026-12-05T12:00:00Z",
    project_id: "project", run_id: "run", category: "change",
  };
  const next = deferredReply();
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "activity_replay") return { steps: [step, { ...step, seq: 2, id: "two", title: "Next step" }] };
    if (op.op === "activity_replay_state" && op.seq === "1") return { run: { id: "run", status: "Stopped" } };
    return next.promise;
  });

  render(ActivityReplay, { props: { projectId: "project", runId: "run", onClose: vi.fn() } });
  await screen.findByText("Stopped by you", { selector: ".chip" });
  await fireEvent.click(screen.getByRole("button", { name: "Next step" }));

  expect(screen.getByTestId("replay-step")).toHaveTextContent("Next step");
  expect(screen.getByText("Loading activity…")).toBeInTheDocument();
  expect(screen.queryByText("Stopped by you")).toBeNull();
  next.resolve({ run: { id: "run", status: "Completed" } });
  expect(await screen.findByText("Done", { selector: ".chip" })).toBeInTheDocument();
});

it("reports a missing TOML array separator at the offending key and line", () => {
  const source = '[roles.coder]\nallow = ["anthropic" "openai"]';
  expect(fromToml(source)).toMatchObject({
    config: null, issues: [expect.objectContaining({ path: "roles.coder.allow", line: 2 })],
  });
  expect(fromToml('[roles.coder]\nallow = ["anthropic", "openai",]')).toMatchObject({
    config: { roles: { coder: { allow: ["anthropic", "openai"] } } }, issues: [],
  });
});

it.each(["review", "roles", "switching", "tasks"])("reports a scalar assignment to the %s table", name => {
  expect(fromToml(`${name} = false`)).toEqual({
    config: null, issues: [{ path: name, line: 1, message: `${name} must be a table` }],
  });
});

it("stages an accepted external link in the projectless chat draft", async () => {
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  daemon.connection.phase = "connected";
  ui.pendingNewWorkflow = { prompt: "Review release", source: null };

  render(NewWorkflowConfirm);
  await fireEvent.click(await screen.findByRole("button", { name: "Put it in the message box" }));

  expect(daemon.chatProjectId).toBe("default");
  expect(ui.draftFor("default")).toBe("Review release");
  expect(ui.pendingNewWorkflow).toBeNull();
  expect(daemon.state.workflowRuns).toEqual({});
});

it("restores the saved close behavior after a rejected write", async () => {
  daemon.connection.native = true;
  const request = vi.spyOn(daemon, "request")
    .mockResolvedValueOnce({ closeBehavior: "quit" })
    .mockRejectedValueOnce(new Error("Refused"));
  render(PreferencesView, { props: { page: "window" } });

  const checkbox = screen.getByTestId("prefs-keep-running");
  await waitFor(() => expect(checkbox).toBeEnabled());
  await fireEvent.click(checkbox);

  expect(request).toHaveBeenLastCalledWith("set_close_behavior", { behavior: "background" });
  expect(checkbox).not.toBeChecked();
  expect(checkbox).toBeEnabled();
  expect(ui.notice).toMatchObject({ level: "error" });
});
