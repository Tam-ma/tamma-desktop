import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { normalizeBrainWaits } from "../../brain/tamma-ai";
import BrainWaitCard from "../canvas/BrainWaitCard.svelte";

afterEach(cleanup);

const raw = {
  count: 2,
  pending: [
    {
      run_id: "run-1",
      wait_id: "wait-1",
      stage_id: "push",
      kind: "action_approval",
      question: "Push the verified branch?",
      options: [
        { id: "approve", label: "Approve" },
        { id: "deny", label: "Deny" },
        { id: "/home/alice/bad id", label: "dropped" },
      ],
      action_key: "push",
      expires_at_ms: 120_000,
    },
    { run_id: "not an id", wait_id: "wait-2", question: "dropped" },
  ],
};

it("keeps only id-shaped waits and options", () => {
  const waits = normalizeBrainWaits(raw);
  expect(waits).toHaveLength(1);
  expect(waits[0]!.options.map((o) => o.id)).toEqual(["approve", "deny"]);
  expect(waits[0]!.kind).toBe("action_approval");
});

it("answers with the chosen option and the note", async () => {
  const [wait] = normalizeBrainWaits(raw);
  const onRespond = vi.fn(async () => true);
  render(BrainWaitCard, { props: { wait: wait!, now: 0, onRespond } });
  expect(screen.getByTestId("brain-wait-question")).toHaveTextContent("Push the verified branch?");
  await fireEvent.input(screen.getByTestId("brain-wait-answer"), { target: { value: "only to the fork" } });
  await fireEvent.click(screen.getByRole("button", { name: "Approve" }));
  expect(onRespond).toHaveBeenCalledWith("approve", "only to the fork");
});

it("disables the options once the wait expired", () => {
  const [wait] = normalizeBrainWaits(raw);
  render(BrainWaitCard, { props: { wait: wait!, now: 200_000, onRespond: vi.fn(async () => true) } });
  expect(screen.getByRole("button", { name: "Approve" })).toBeDisabled();
});

it("treats expires_at_ms === 0 as no deadline and keeps escalation options enabled", async () => {
  const zeroExpiry = {
    count: 1,
    pending: [
      {
        run_id: "run-zero",
        wait_id: "wait-zero",
        stage_id: "implement",
        kind: "escalation",
        question: "How should we proceed?",
        options: [
          { id: "retry", label: "Continue with my answer" },
          { id: "abort", label: "Stop this work" },
        ],
        expires_at_ms: 0,
      },
    ],
  };
  const [wait] = normalizeBrainWaits(zeroExpiry);
  expect(wait!.expiresAtMs).toBeNull();
  const onRespond = vi.fn(async () => true);
  render(BrainWaitCard, { props: { wait: wait!, now: 1_800_000_000_000, onRespond } });
  const retryBtn = screen.getByRole("button", { name: "Continue with my answer" });
  const abortBtn = screen.getByRole("button", { name: "Stop this work" });
  expect(retryBtn).toBeEnabled();
  expect(abortBtn).toBeEnabled();
  await fireEvent.click(retryBtn);
  expect(onRespond).toHaveBeenCalledWith("retry", "");
});

it("also treats a raw expiresAtMs: 0 prop as no deadline inside BrainWaitCard", () => {
  render(BrainWaitCard, {
    props: {
      wait: {
        runId: "run-raw-zero",
        waitId: "wait-raw-zero",
        stageId: "implement",
        kind: "escalation",
        question: "Still waiting",
        options: [{ id: "retry", label: "Continue" }],
        actionKey: null,
        expiresAtMs: 0,
      },
      now: 1_800_000_000_000,
      onRespond: vi.fn(async () => true),
    },
  });
  expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
});

it("preserves and displays the full untruncated plan body and truncation notice", () => {
  const longPlan = `## Full Plan\n${"step detail line\n".repeat(650)}PLAN_END_MARKER_4491`;
  expect(longPlan.length).toBeGreaterThan(10_000);
  const sha = "a".repeat(64);
  const [wait] = normalizeBrainWaits({
    count: 1,
    pending: [
      {
        run_id: "run-plan",
        wait_id: "wait-plan",
        stage_id: "plan",
        kind: "plan_decision",
        question: "Approve this plan?",
        options: [{ id: "approve", label: "Approve" }],
        expires_at_ms: 0,
        binds: "plan",
        plan_stage_id: "plan",
        plan_body: longPlan,
        plan_sha256: sha,
        plan_truncated: true,
      },
    ],
  });
  expect(wait).toBeDefined();
  expect(wait!.binds).toBe("plan");
  expect(wait!.planStageId).toBe("plan");
  expect(wait!.planSha256).toBe(sha);
  expect(wait!.planBody).toBe(longPlan);
  expect(wait!.planTruncated).toBe(true);

  render(BrainWaitCard, { props: { wait: wait!, now: 0, onRespond: vi.fn(async () => true) } });
  const planEl = screen.getByTestId("brain-wait-plan");
  expect(planEl.textContent).toBe(longPlan);
  expect(planEl.textContent).toContain("PLAN_END_MARKER_4491");
  expect(screen.getByTestId("brain-wait-plan-truncated")).toBeVisible();
});
