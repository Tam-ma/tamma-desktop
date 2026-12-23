import { cleanup, render, screen, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { normalizeSimulation } from "../../config/layers";
import type { MessageItem, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents, parseQuotaOffer } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import OrcRow from "../canvas/OrcRow.svelte";
import QuotaPill from "../canvas/QuotaPill.svelte";
import StatusBar from "../status/StatusBar.svelte";

const SENTENCE = "Claude is out of weekly usage until Dec 5 04:59.";
const QUOTA = {
  workflow_id: "orc-shop",
  account_id: "claude-main",
  provider: "Claude",
  window: "weekly",
  resets_at_ms: 1_890_000_000_000,
  message: SENTENCE,
  switch_to: null,
};

let seq = 0;
function stored(type: string, payload: Record<string, unknown>): StoredEvent {
  seq += 1;
  return {
    seq: String(seq),
    event_id: `e-${seq}`,
    type,
    schema_version: 1,
    recorded_at: "2026-12-02T10:00:00Z",
    correlation_id: `c-${seq}`,
    payload,
    tags: [],
  };
}

function reply(item: Partial<MessageItem>): MessageItem {
  return { kind: "message", id: "m-1", role: "orc", author: "orc", text: "", at: 0, streaming: false, ...item };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  Object.assign(daemon.state, initialDaemonState());
});

describe("the chat's account runs out and another ranked account has usage", () => {
  const NOTE = "Claude (main) is out until Dec 5 04:59; continuing on Claude (msd).";

  it("continues on the fallback, says so in the chat, and moves the provider indicators to it", async () => {
    Object.assign(daemon.state, initialDaemonState());
    const fx: Effect[] = [];
    applyStoredEvents(
      daemon.state,
      [
        stored("PROVIDER.QUOTA.UPDATED", { accountId: "claude-main", provider: "claude", account: "main", status: "active" }),
        stored("PROVIDER.QUOTA.UPDATED", { accountId: "claude-msd", provider: "claude", account: "msd", status: "standby" }),
      ],
      true,
      fx,
    );
    expect(daemon.state.quota.account).toBe("main");
    // The hub moved the chat on its own (mode automatic) and the reply opens with why.
    applyStoredEvents(
      daemon.state,
      [
        stored("PROVIDER_FAILOVER.QUOTA.FELL_BACK", {
          workflowId: "orc-shop", role: "orchestrator", mode: "automatic", fromAccountId: "claude-main", fromModel: "opus",
          fromReason: "out_of_usage", toAccountId: "claude-msd", toModel: "opus", toPosition: 1, window: "weekly", resetsAt: 1_890_000_000_000,
        }),
        stored("ORC.MESSAGE.APPENDED", { projectId: "shop", text: `${NOTE}\n\nHere is the plan.`, author: "orc", failure: null, messageId: "m-9", quota: null }),
      ],
      false,
      fx,
    );
    expect(fx.filter((e) => e.type === "notice")).toEqual([]);
    // The title-bar indicator shows the fallback account; the status bar lists the switch.
    expect(daemon.state.quota.account).toBe("msd");
    expect(daemon.state.accounts.find((a) => a.id === "claude-main")?.status).toBe("exhausted");
    expect(daemon.state.failover.at(-1)).toMatchObject({ from: "claude-main", to: "claude-msd", reason: "exhausted", workflowId: "orc-shop" });
    render(QuotaPill);
    expect(screen.getByTestId("quota-pill").getAttribute("aria-label")).toContain("msd");
    render(StatusBar);
    await userEvent.click(screen.getByTestId("provider-health"));
    const pop = await screen.findByTestId("provider-health-popover");
    expect(within(pop).getByTestId("provider-health-switch")).toHaveTextContent("claude account main → claude account msd ran out");

    const row = daemon.state.threads["shop"]?.find((r) => r.kind === "message" && r.role === "orc") as MessageItem | undefined;
    expect(row?.text.startsWith(NOTE)).toBe(true);
    expect(row?.failure ?? null).toBeNull();
    render(OrcRow, { props: { item: row! } });
    expect(screen.getByText(/continuing on Claude \(msd\)/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Switch to/ })).toBeNull();
    expect(screen.queryByTestId("quota-switch-offer")).toBeNull();
  });
});

describe("the chat's account runs out and no other account has usage", () => {
  it("projects the real reason with no account to switch to", () => {
    const s = initialDaemonState();
    const fx: Effect[] = [];
    applyStoredEvents(s, [stored("ORC.MESSAGE.APPENDED", { projectId: "shop", text: SENTENCE, author: "orc", failure: "quota_exhausted", quota: QUOTA })], true, fx);
    const row = s.threads["shop"]?.find((r) => r.kind === "message") as MessageItem | undefined;
    expect(row?.failure).toBe("quota_exhausted");
    expect(row?.text).toBe(SENTENCE);
    expect(row?.quota).toEqual({ workflowId: "orc-shop", accountId: "claude-main", window: "weekly", resetsAt: 1_890_000_000_000, switchTo: null });
    expect(parseQuotaOffer({ account_id: "a" })).toBeNull();
  });

  it("stops with the reason and shows no switch button", () => {
    const call = vi.spyOn(daemon, "call");
    render(OrcRow, { props: { item: reply({ text: SENTENCE, failure: "quota_exhausted", quota: parseQuotaOffer(QUOTA) }) } });
    expect(screen.getByTestId("quota-reason")).toHaveTextContent(SENTENCE);
    expect(screen.queryByText(/Check your provider connection/)).toBeNull();
    expect(screen.queryAllByRole("button", { name: /Switch to/ })).toHaveLength(0);
    expect(call).not.toHaveBeenCalled();
  });

  it("never shows a switch button, even for an older message that carried an offer", () => {
    const legacy = parseQuotaOffer({ ...QUOTA, switch_to: { instance_id: "claude-msd", model: "opus", position: 1, offer_id: "offer-1" } });
    expect(legacy?.switchTo).not.toBeNull();
    render(OrcRow, { props: { item: reply({ text: SENTENCE, failure: "quota_exhausted", quota: legacy }) } });
    expect(screen.getByTestId("quota-reason")).toHaveTextContent(SENTENCE);
    expect(screen.queryAllByRole("button", { name: /Switch to/ })).toHaveLength(0);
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
