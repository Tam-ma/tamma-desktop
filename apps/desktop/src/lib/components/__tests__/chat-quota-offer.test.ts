import { render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { normalizeSimulation } from "../../config/layers";
import type { MessageItem, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents, parseQuotaOffer } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import OrcRow from "../canvas/OrcRow.svelte";

const SENTENCE = "Claude is out of weekly usage until Dec 5 04:59.";
const QUOTA = {
  workflow_id: "orc-shop",
  account_id: "claude-main",
  provider: "Claude",
  window: "weekly",
  resets_at_ms: 1_890_000_000_000,
  message: SENTENCE,
  switch_to: { instance_id: "claude-msd", model: "opus", position: 1, offer_id: "offer-1" },
};

function appended(payload: Record<string, unknown>): StoredEvent {
  return {
    seq: "1",
    event_id: "e-1",
    type: "ORC.MESSAGE.APPENDED",
    schema_version: 1,
    recorded_at: "2026-12-02T10:00:00Z",
    correlation_id: "c-1",
    payload,
    tags: [],
  };
}

afterEach(() => vi.restoreAllMocks());

describe("an out-of-usage chat reply", () => {
  it("projects the real reason and the offered account", () => {
    const s = initialDaemonState();
    const fx: Effect[] = [];
    applyStoredEvents(s, [appended({ projectId: "shop", text: SENTENCE, author: "orc", failure: "quota_exhausted", quota: QUOTA })], true, fx);
    const row = s.threads["shop"]?.find((r) => r.kind === "message") as MessageItem | undefined;
    expect(row?.failure).toBe("quota_exhausted");
    expect(row?.text).toBe(SENTENCE);
    expect(row?.quota).toEqual({
      workflowId: "orc-shop",
      accountId: "claude-main",
      window: "weekly",
      resetsAt: 1_890_000_000_000,
      switchTo: { offerId: "offer-1", instanceId: "claude-msd", model: "opus" },
    });
    // An offer without its id cannot be accepted, so none is shown.
    expect(parseQuotaOffer({ ...QUOTA, switch_to: { instance_id: "claude-msd", model: "opus" } })?.switchTo).toBeNull();
    expect(parseQuotaOffer({ account_id: "a" })).toBeNull();
    expect(parseQuotaOffer({ ...QUOTA, switch_to: null })?.switchTo).toBeNull();
  });

  it("shows the reason and switches only when the person clicks", async () => {
    const call = vi.spyOn(daemon, "call").mockResolvedValue({ status: "selected" } as never);
    const item: MessageItem = {
      kind: "message",
      id: "m-1",
      role: "orc",
      author: "orc",
      text: SENTENCE,
      at: 0,
      streaming: false,
      failure: "quota_exhausted",
      quota: parseQuotaOffer(QUOTA),
    };
    render(OrcRow, { props: { item } });
    expect(screen.getByTestId("quota-reason")).toHaveTextContent(SENTENCE);
    expect(screen.queryByText(/Check your provider connection/)).toBeNull();
    expect(call).not.toHaveBeenCalled();

    await userEvent.click(screen.getByRole("button", { name: "Switch to claude-msd?" }));
    expect(call).toHaveBeenCalledWith({
      op: "routing_switch_accept",
      workflow_id: "orc-shop",
      offer_id: "offer-1",
      instance_id: "claude-msd",
      model: "opus",
    });
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Switched to claude-msd."));
    expect(screen.queryByRole("button", { name: /Switch to/ })).toBeNull();
  });

  it("offers no switch when no other account has usage left", () => {
    const item: MessageItem = {
      kind: "message",
      id: "m-2",
      role: "orc",
      author: "orc",
      text: "Claude is out of weekly usage; it did not say when it resets.",
      at: 0,
      streaming: false,
      failure: "quota_exhausted",
      quota: parseQuotaOffer({ ...QUOTA, switch_to: null }),
    };
    render(OrcRow, { props: { item } });
    expect(screen.getByTestId("quota-reason")).toHaveTextContent("did not say when it resets");
    expect(screen.queryByTestId("quota-switch-offer")).toBeNull();
  });
});

describe("the routing dry run", () => {
  it("marks the used-up account with its reset time and names the fallback", () => {
    const sim = normalizeSimulation({
      status: "selected",
      chain_id: "coding",
      selected: { instance_id: "b", model: "m" },
      decisions: [
        { position: 0, instance_id: "a", model: "m", eligible: false, exclusions: [{ reason: "quota_exhausted", window: "weekly", resets_at_ms: 1_890_000_000_000 }] },
        { position: 1, instance_id: "b", model: "m", eligible: true, exclusions: [] },
      ],
      exhausted: [{ instance_id: "a", model: "m", position: 0, window: "weekly", resets_at_ms: 1_890_000_000_000 }],
      fallback: { instance_id: "b", model: "m", position: 1, instead_of: "a" },
    });
    expect(sim.fallback).toEqual({ account: "b", model: "m", insteadOf: "a" });
    expect(sim.steps[0]).toMatchObject({ exhausted: true, exhaustedUntil: 1_890_000_000_000, chosen: false });
    expect(sim.steps[1]).toMatchObject({ exhausted: false, exhaustedUntil: null, chosen: true });
    expect(normalizeSimulation({ status: "selected", decisions: [] }).fallback).toBeNull();
  });
});
