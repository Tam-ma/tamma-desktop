import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { buildEditApprovalPreview, relativizeProjectPath } from "../approvals/edit-preview";
import ComposerModelPicker from "../components/canvas/ComposerModelPicker.svelte";
import LineageView from "../components/lineage/LineageView.svelte";
import PrPanel from "../components/right/PrPanel.svelte";
import RightPane from "../components/right/RightPane.svelte";
import StatusBar from "../components/status/StatusBar.svelte";
import ConfigStudio from "../components/views/ConfigStudio.svelte";
import ReadingRoom from "../components/views/ReadingRoom.svelte";
import { cloneConfig, presetConfig } from "../config/studio";
import type { WorkDocument } from "../connectors/model";
import { explainDecision, type DecisionEvaluationRecord } from "../decisions/fast-decisions";
import { normalizeLawhDecision } from "../lawh/decisions";
import { humanizePlanText } from "../lawh/document-view";
import { generations } from "../lineage/model";
import { reversible } from "../reversible/actions.svelte";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import { ui } from "../stores/ui.svelte";

function makeDecision(id: string, at: number, projectId = "project", status: "open" | "withdrawn" = "open") {
  return normalizeLawhDecision({ decisionId: id, projectId, status, wording: { title: id } }, undefined, at)!;
}

function makeLineageDoc(id: string, revision: number, lineageId: string, inputs: string[] = []) {
  return {
    state: revision === 1 ? "draft" : "accepted",
    envelope: {
      documentId: id,
      documentType: "plan",
      revision,
      lineageId,
      inputIds: inputs,
      schemaVersion: 1,
      parentRevision: revision > 1 ? revision - 1 : null,
      contentDigest: `digest-${id}`,
      body: { title: `Title ${id}` },
    },
  };
}

function makeEval(fields: Partial<DecisionEvaluationRecord>): DecisionEvaluationRecord {
  return {
    id: "eval-1",
    at: 1,
    correlationId: null,
    pointId: "P4",
    mode: "act",
    answers: {},
    chosenAction: "baseline",
    engine: "jev",
    fallbackReason: null,
    model: null,
    latencyMs: 12,
    inputTokens: 10,
    costUsd: 0,
    ...fields,
  };
}

beforeEach(() => {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "project";
  daemon.approvals = [];
  daemon.modelCatalog = [];
  daemon.connection.native = false;
  daemon.connection.phase = "idle";
  ui.setRightTab("lawh");
  ui.focusDecision = null;
  ui.lineageDocument = null;
  ui.notice = null;
  ui.closeView();
  reversible.clear();
});

afterEach(() => {
  cleanup();
  reversible.clear();
  vi.restoreAllMocks();
  ui.closeView();
  ui.lineageDocument = null;
});

describe("PR #454 audit fixes", () => {
  it("1. RightPane Decisions badge agrees with StatusBar and ReadingRoom across projects", () => {
    daemon.state.decisions = [makeDecision("local", 5, "project"), makeDecision("elsewhere", 7, "other")];
    render(StatusBar);
    render(RightPane);
    render(ReadingRoom);
    const pane = within(screen.getByTestId("right-pane"));
    const room = within(screen.getByTestId("reading-room"));
    expect(pane.getByTestId("decision-elsewhere")).toBeVisible();
    expect(pane.getByTestId("decision-local")).toBeVisible();
    expect(screen.getByTestId("escalation-badge")).toHaveTextContent("2");
    expect(room.getByRole("button", { name: /pending/i })).toHaveTextContent("2");
    expect(pane.getByTestId("right-tab-lawh-count")).toHaveTextContent("2");
  });

  it("1b. RightPane includes cross-project pending approvals in both cards and badge", () => {
    daemon.approvals = [
      {
        turnId: "t-other",
        requestId: "r-other",
        toolName: "Bash",
        summary: "npm test",
        detail: "npm test",
        expiresAt: Date.now() + 60_000,
        projectId: "other",
        subThreadId: null,
      },
    ];
    render(StatusBar);
    render(RightPane);
    render(ReadingRoom);
    const pane = within(screen.getByTestId("right-pane"));
    const room = within(screen.getByTestId("reading-room"));
    expect(pane.getByTestId("right-pane-approvals")).toBeVisible();
    expect(screen.getByTestId("escalation-badge")).toHaveTextContent("1");
    expect(room.getByRole("button", { name: /pending/i })).toHaveTextContent("1");
    expect(pane.getByTestId("right-tab-lawh-count")).toHaveTextContent("1");
  });

  it("2. ReadingRoom Show all decisions selects the All filter without closing ReadingRoom", async () => {
    daemon.state.decisions = [makeDecision("settled", 1, "project", "withdrawn")];
    ui.openView("inbox");
    render(ReadingRoom);
    await fireEvent.click(screen.getByRole("button", { name: "Show all decisions" }));
    expect(ui.view).toBe("inbox");
    expect(screen.getByRole("button", { name: /^All/ })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("decision-settled")).toBeVisible();
  });

  it("3. ReadingRoom empty Pending view reports snoozed/archived decision count instead of running projects", () => {
    daemon.state.projects = [
      {
        id: "p1",
        name: "Running One",
        scratch: false,
        branch: "main",
        pr: null,
        status: "running",
        currentTask: "Build",
        activeSubThreads: 0,
        pendingDecisions: 0,
        completed: false,
      },
      {
        id: "p2",
        name: "Running Two",
        scratch: false,
        branch: "main",
        pr: null,
        status: "running",
        currentTask: "Test",
        activeSubThreads: 0,
        pendingDecisions: 0,
        completed: false,
      },
    ];
    daemon.state.decisions = [makeDecision("hidden", 1, "project", "open")];
    reversible.perform("archive", "hidden", "Archived card");
    render(ReadingRoom);
    expect(screen.getByTestId("reading-empty")).toHaveTextContent(/1 decision.*snoozed or archived/);

    cleanup();
    daemon.state.projects = [];
    render(ReadingRoom);
    expect(screen.getByTestId("reading-empty")).toHaveTextContent(/1 decision.*snoozed or archived/);
  });

  it("4. PrPanel ignores late async responses for a previously selected PR", async () => {
    let finishPr!: (value: unknown) => void;
    let finishStack!: (value: unknown) => void;
    const stalePr = new Promise((resolve) => {
      finishPr = resolve;
    });
    const staleStack = new Promise((resolve) => {
      finishStack = resolve;
    });
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: { op: string; number?: number; stack_id?: string } };
      if (op.op === "pr_read" && op.number === 1) return stalePr;
      if (op.op === "pr_read") return { pr: { number: 2, title: "Current", head_sha: "current-head" } };
      if (op.op === "stack_status" && op.stack_id === "stack-1") return staleStack;
      if (op.op === "stack_status")
        return { health: "healthy", stack: { stack_id: "stack-2", legs: [{ branch: "feat/current", pr_number: 2 }] } };
      return {};
    });

    const view = render(PrPanel, { repo: "test/project", number: 1, stackId: "stack-1" });
    await view.rerender({ number: 2, stackId: "stack-2" });
    await screen.findByText("#2 Current");
    expect(await screen.findByText("feat/current")).toBeVisible();

    finishPr({ pr: { number: 1, title: "Previous", head_sha: "old-head" } });
    finishStack({
      health: "needs_restack",
      stack: { stack_id: "stack-1", legs: [{ branch: "feat/old", pr_number: 1 }] },
    });
    await new Promise<void>((resolve) => {
      setImmediate(resolve);
    });
    await tick();

    expect(screen.getByTestId("pr-panel")).toHaveTextContent("#2 Current");
    expect(screen.getByTestId("pr-panel")).not.toHaveTextContent("#1 Previous");
    expect(screen.getByRole("button", { name: "Add comment on current" })).toBeEnabled();
    expect(screen.getByTestId("stack-layers")).toHaveTextContent("feat/current");
  });

  it("5. fast-decisions explainDecision reports refusal for refused P4 tool calls", () => {
    const refused = explainDecision(makeEval({ pointId: "P4", chosenAction: "refuse", outcome: { actualAction: "refuse" } }));
    expect(refused.tone).toBe("applied");
    expect(refused.sentence).toMatch(/refused|blocked/i);
    expect(refused.sentence).not.toMatch(/asked for your approval/i);

    const asked = explainDecision(makeEval({ pointId: "P4", chosenAction: "ask" }));
    expect(asked.sentence).toContain("asked for your approval");
  });

  it("6. LineageView clears old document details when switching to an issue without that document", async () => {
    daemon.connection.phase = "connected";
    const head = makeLineageDoc("head", 2, "main");
    const child = makeLineageDoc("child", 1, "review");
    const request = vi
      .spyOn(daemon, "request")
      .mockResolvedValueOnce({ documents: [head] })
      .mockResolvedValueOnce({ document: head })
      .mockResolvedValue({ documents: [child] });

    render(LineageView);
    await fireEvent.click(await screen.findByTestId("lineage-node-head"));
    await screen.findByTestId("lineage-detail");

    await fireEvent.input(screen.getByRole("textbox"), { target: { value: "NEW-1" } });
    await fireEvent.click(screen.getByRole("button", { name: /load/i }));
    await screen.findByTestId("lineage-node-child");

    expect(request.mock.calls.length).toBeGreaterThanOrEqual(3);
    expect(screen.queryByTestId("lineage-detail")).toBeNull();
  });

  it("7. ConfigStudio Reset on Approvals restores breaking-change gate and min approvals without clobbering hidden autonomy", async () => {
    const original = cloneConfig(presetConfig("balanced-75"));
    original.autonomy = 42;
    daemon.state.config = cloneConfig(original);
    daemon.state.autonomy = 42;

    render(ConfigStudio, { page: "approvals" });
    const gate = screen.getByTestId("config-human-on-breaking");
    await fireEvent.click(gate);
    await fireEvent.click(screen.getByTestId("config-approvals-more"));
    expect(gate).toHaveAttribute("aria-checked", String(!original.review.humanOnBreaking));

    await fireEvent.click(screen.getByTestId("config-reset-review"));
    expect(gate).toHaveAttribute("aria-checked", String(original.review.humanOnBreaking));
    expect(screen.getByTestId("config-approvals-fewer").nextElementSibling).toHaveTextContent(String(original.review.minApprovals));
    // The autonomy level (42) has its own home (Automation → Autonomy) and is never reset with this page.
    expect(daemon.state.autonomy).toBe(42);
  });

  it("7b. ConfigStudio never shows an autonomy control: the level has one home, Automation → Autonomy", async () => {
    const original = cloneConfig(presetConfig("balanced-75"));
    daemon.state.config = cloneConfig(original);
    daemon.state.autonomy = original.autonomy;

    for (const page of ["presets", "approvals", "fallback", "file", "layers"] as const) {
      render(ConfigStudio, { page });
      expect(screen.queryByTestId("config-autonomy"), page).toBeNull();
      cleanup();
    }
    render(ConfigStudio, { page: "approvals" });
    const gate = screen.getByTestId("config-human-on-breaking");
    await fireEvent.click(gate);
    expect(gate).toHaveAttribute("aria-checked", String(!original.review.humanOnBreaking));
    await fireEvent.click(screen.getByTestId("config-reset-review"));
    expect(gate).toHaveAttribute("aria-checked", String(original.review.humanOnBreaking));
    expect(daemon.state.autonomy).toBe(original.autonomy);
  });

  it("8. relativizeProjectPath omits the absolute slash for filesystem root", () => {
    expect(relativizeProjectPath("/")).not.toMatch(/^\//);
    expect(relativizeProjectPath("/")).toBe("");
    expect(relativizeProjectPath("///")).toBe("");
  });

  it("dead-code cleanup preserves unified diff parsing, vote preservation, text capitalization, lineage cycles, and empty model picker", async () => {
    // approvals/edit-preview.ts:358, :364
    const preview = buildEditApprovalPreview(
      "patch",
      ["--- a/foo.ts\t2026-01-01", "+++ b/foo.ts\t2026-01-02", "@@ -1 +1 @@", "-a", "+b"].join("\n"),
    );
    expect(preview?.files[0]).toMatchObject({ path: "foo.ts", action: "edit", additions: 1, deletions: 1 });

    // lawh/decisions.ts:65
    const existing = normalizeLawhDecision({
      decisionId: "d1",
      wording: { question: "Pick?", options: [{ id: "a", label: "A" }, { id: "b", label: "B" }] },
      votes: { a: 2, b: 3 },
    })!;
    const updated = normalizeLawhDecision({ decisionId: "d1", votes: { a: 0 } }, existing)!;
    expect(updated.options.map((o) => [o.id, o.votes])).toEqual([
      ["a", 0],
      ["b", 3],
    ]);

    // lawh/document-view.ts:68
    expect(humanizePlanText("step-1.files must stay small.", { "step-1": "Parse input" })).toBe(
      "Files for 'Parse input' must stay small.",
    );

    // lineage/model.ts:86
    const a: WorkDocument = {
      id: "a",
      type: "plan",
      revision: 1,
      lineageId: "la",
      inputIds: ["b"],
      schemaVersion: 1,
      parentRevision: null,
      state: "draft",
      digest: "da",
      title: "A",
      issueId: "TAM-1",
      createdAt: null,
      body: {},
    };
    const b: WorkDocument = { ...a, id: "b", lineageId: "lb", inputIds: ["a"], digest: "db", title: "B" };
    expect(generations([a, b]).flat().map((d) => d.id).sort()).toEqual(["a", "b"]);

    // components/canvas/ComposerModelPicker.svelte:243
    render(ComposerModelPicker, { projectId: "project", fallbackLabel: "Auto" });
    await fireEvent.click(screen.getByTestId("composer-provider"));
    expect(screen.getByTestId("model-picker-default")).toBeVisible();
    expect(screen.queryByTestId("model-picker-none")).toBeNull();
  });
});
