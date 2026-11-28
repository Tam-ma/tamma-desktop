import { describe, expect, it } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents, MAX_DCB_LOG, seqGreater } from "./projection";
import { initialDaemonState, type Effect } from "./reducer";

let n = 0;
function ev(type: string, payload: Record<string, unknown>, seq?: string): StoredEvent {
  n += 1;
  return {
    seq: seq ?? String(n),
    event_id: `e-${n}`,
    type,
    schema_version: 1,
    recorded_at: "2026-11-28T10:00:00Z",
    correlation_id: `c-${n}`,
    payload,
    tags: [],
  };
}

function live() {
  const s = initialDaemonState();
  const fx: Effect[] = [];
  applyStoredEvents(s, [], true, fx);
  n = 0;
  return s;
}

describe("seqGreater", () => {
  it("compares decimal strings beyond 2^53 without precision loss", () => {
    expect(seqGreater("10", "9")).toBe(true);
    expect(seqGreater("9", "10")).toBe(false);
    expect(seqGreater("9007199254740993", "9007199254740992")).toBe(true);
    expect(seqGreater("0007", "7")).toBe(false);
    expect(seqGreater("7", "7")).toBe(false);
  });
});

describe("live projection", () => {
  it("starts from an empty projection (no demo rows) on reset", () => {
    const s = live();
    expect(s.projects).toEqual([]);
    expect(s.decisions).toEqual([]);
    expect(s.quota.level).toBe("unknown");
  });

  it("dedupes replayed events by seq and bounds the raw DCB log", () => {
    const s = live();
    const fx: Effect[] = [];
    const reg = ev("PROJECT.REGISTRATION.RECORDED", { projectId: "p1", name: "One" }, "5");
    applyStoredEvents(s, [reg], false, fx);
    applyStoredEvents(s, [reg, ev("PROJECT.REGISTRATION.RECORDED", { projectId: "p1", name: "Stale" }, "4")], false, fx);
    expect(s.projects.map((p) => p.name)).toEqual(["One"]);
    expect(s.lastSeq).toBe("5");
    const many = Array.from({ length: MAX_DCB_LOG + 20 }, (_, i) => ev("UNKNOWN.THING.HAPPENED", {}, String(100 + i)));
    applyStoredEvents(s, many, false, fx);
    expect(s.dcb.length).toBe(MAX_DCB_LOG);
  });

  it("ignores malformed payloads instead of guessing", () => {
    const s = live();
    applyStoredEvents(s, [ev("POLICY.AUTONOMY.CHANGED", { value: 12 }), ev("POLICY.AUTONOMY.CHANGED", { value: "90" }), ev("PROJECT.COMPLETION.FLAGGED", { projectId: 3 })], false, []);
    expect(s.autonomy).toBe(initialDaemonState().autonomy);
    expect(s.projects).toEqual([]);
  });

  it("projects Lawh publish → votes → lock without double counting my vote", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(
      s,
      [
        ev("LAWH.DECISION.PUBLISHED", {
          decisionId: "d1",
          projectId: "p1",
          title: "Pick",
          severity: "always_escalate",
          options: [{ id: "a", label: "A", votes: 1 }, { id: "b", label: "B" }, { label: "no id" }],
        }),
        ev("LAWH.DECISION.VOTED", { decisionId: "d1", optionId: "a", voter: "you" }),
        ev("LAWH.DECISION.VOTED", { decisionId: "d1", optionId: "b", voter: "you" }),
        ev("LAWH.DECISION.VOTED", { decisionId: "d1", optionId: "b", voter: "you" }),
        ev("LAWH.DECISION.VOTED", { decisionId: "d1", optionId: "b", voter: "astra" }),
      ],
      false,
      fx,
    );
    const d = s.decisions[0]!;
    expect(d.severity).toBe("always_escalate");
    expect(d.options.map((o) => [o.id, o.votes])).toEqual([["a", 1], ["b", 2]]);
    expect(d.myVote).toBe("b");
    expect(fx).toContainEqual({ type: "attention", tab: "lawh" });
    expect(s.threads["p1"]?.some((i) => i.kind === "decision")).toBe(true);

    applyStoredEvents(s, [ev("LAWH.DECISION.LOCKED", { decisionId: "d1", optionId: "b" }), ev("LAWH.DECISION.VOTED", { decisionId: "d1", optionId: "a", voter: "x" })], false, []);
    expect(d.lockedOption).toBe("b");
    expect(d.status).toBe("decided");
    expect(d.options[0]!.votes).toBe(1); // votes after lock are ignored
  });

  it("fails over on QUOTA.EXHAUSTED and switches back on QUOTA.RECOVERED", () => {
    const s = live();
    const fx: Effect[] = [];
    applyStoredEvents(
      s,
      [
        ev("PROVIDER.QUOTA.UPDATED", { accountId: "claude", provider: "Claude", account: "Max", status: "active", live: { pct: 40 } }),
        ev("PROVIDER.QUOTA.UPDATED", { accountId: "codex", provider: "OpenAI", account: "Pro", status: "standby", live: { pct: 10 } }),
      ],
      false,
      fx,
    );
    expect(s.quota).toMatchObject({ provider: "Claude", account: "Max", sessionPct: 40 });

    applyStoredEvents(s, [ev("PROVIDER.QUOTA.EXHAUSTED", { accountId: "claude", to: "codex", task: "D5-2" })], false, fx);
    expect(s.accounts.find((a) => a.id === "claude")?.status).toBe("exhausted");
    expect(s.quota.provider).toBe("OpenAI");
    expect(s.failover.at(-1)).toMatchObject({ from: "claude", to: "codex", reason: "exhausted" });

    applyStoredEvents(s, [ev("PROVIDER.QUOTA.RECOVERED", { accountId: "claude", switchedFrom: "codex", live: { pct: 3 } })], false, fx);
    expect(s.accounts.find((a) => a.id === "claude")?.status).toBe("active");
    expect(s.accounts.find((a) => a.id === "codex")?.status).toBe("standby");
    expect(s.failover.at(-1)).toMatchObject({ from: "codex", to: "claude", reason: "recovered" });
    expect(s.quota.provider).toBe("Claude");
    expect(fx.some((e) => e.type === "notice" && /switched back/.test(e.message))).toBe(true);
  });
});
