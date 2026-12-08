import { cleanup, render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { ui } from "../../stores/ui.svelte";
import { afterEach, expect, it } from "vitest";
import { readableOutput } from "../../lawh/document-view";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { projectStoredEvent } from "../../stores/projection";
import StatusBar from "../status/StatusBar.svelte";
import SubThreadView from "../dock/SubThreadView.svelte";
import Approvals from "../../../test/components/ProjectApprovals.svelte";

afterEach(() => {
  cleanup();
  daemon.approvals = [];
  daemon.liveChildren = [];
  Object.assign(daemon.state, initialDaemonState());
});

it("renders the plan and review text with issue severity and verdict", () => {
  expect(readableOutput(JSON.stringify({ tasks: [{ title: "Add a regression test", files: ["test.ts"] }] }))).toContain("1. Add a regression test\ntest.ts");
  const review = readableOutput(JSON.stringify({ summary: "One issue", issues: [{ id: "A", severity: "major", description: "Missing test", proposedAction: "Cover zero" }], verdict: "request_changes" }));
  expect(review).toContain("Issues\n• A: major: Missing test — Cover zero");
  expect(review).toContain("Verdict\n• request changes");
});

it("keeps a finished stage active during a fix and exposes its approval to the conversation", async () => {
  const sub = { id: "w:implement", agent: "implementer", projectId: "p", title: "Implement", status: "done" as const, lines: [] };
  daemon.state.subThreads = [sub];
  daemon.state.activeProjectId = "p";
  daemon.liveChildren = [sub.id];
  expect(daemon.activeSubThreads[0]?.status).toBe("running");
  daemon.approvals = [{ turnId: "fix", requestId: "req", projectId: "p", subThreadId: sub.id, toolName: "Write", detail: "test.ts", summary: "test.ts", expiresAt: null }];
  expect(daemon.activeSubThreads[0]?.status).toBe("waiting");
  expect(daemon.doneSubThreads).toHaveLength(0);
  render(Approvals, { props: { projectId: "p" } });
  expect(screen.getByRole("button", { name: "Deny" })).toBeInTheDocument();
  render(StatusBar);
  await userEvent.click(screen.getByRole("button", { name: "Waiting on you (1)" }));
  expect(screen.getByTestId("approval-card")).toContainElement(document.activeElement as HTMLElement);
  expect(ui.dockTab).toBe(sub.id);
  render(SubThreadView, { props: { sub } });
  expect(screen.getByRole("textbox", { name: "Message @implementer" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Send to @implementer" })).toBeInTheDocument();
});

it("counts registered repositories even before their first worktree", () => {
  projectStoredEvent(daemon.state, { type: "PROJECT.REGISTRATION.RECORDED", seq: "1", schema_version: 1, event_id: "e", recorded_at: "", correlation_id: "p", tags: [], payload: { projectId: "p", registered: true } }, []);
  render(StatusBar);
  expect(screen.getByText("Repositories · 1 found")).toBeInTheDocument();
});
