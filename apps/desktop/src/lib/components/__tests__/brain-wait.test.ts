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
