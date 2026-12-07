import { describe, expect, it } from "vitest";
import { demoSnapshot } from "../../test/fixtures/demo-data";
import type { DaemonEvent, InterventionItem } from "../ipc/types";
import { applyBatch, initialDaemonState, MAX_SUBTHREAD_LINES } from "./reducer";

const NOW = 1_800_000_000_000;

function seeded() {
  const s = initialDaemonState();
  applyBatch(s, [{ kind: "snapshot", snapshot: demoSnapshot(NOW) }]);
  return s;
}

describe("projection reducer", () => {
  it("closes the quit prompt when the host says it is no longer wanted", () => {
    const state = initialDaemonState();
    expect(applyBatch(state, [{ kind: "shell.quit_prompt", count: -1 }])).toEqual([{ type: "quit_prompt", count: -1 }]);
    expect(applyBatch(state, [{ kind: "shell.quit_prompt_closed" }])).toEqual([{ type: "quit_prompt", count: null }]);
  });

  it("applies a snapshot and keeps a still-valid selection", () => {
    const s = seeded();
    expect(s.activeProjectId).toBe("tamma-desktop");
    s.activeProjectId = "lawh";
    applyBatch(s, [{ kind: "snapshot", snapshot: demoSnapshot(NOW) }]);
    expect(s.activeProjectId).toBe("lawh");
  });

  it("streams deltas into the target message and closes it on done", () => {
    const s = seeded();
    const events: DaemonEvent[] = [
      { kind: "orc.item", projectId: "lawh", item: { kind: "message", id: "r1", role: "orc", author: "orc", text: "", at: NOW, streaming: true } },
      { kind: "orc.delta", projectId: "lawh", itemId: "r1", text: "Hello", done: false },
      { kind: "orc.delta", projectId: "lawh", itemId: "r1", text: " world", done: true },
    ];
    applyBatch(s, events);
    expect(s.threads["lawh"]?.at(-1)).toMatchObject({ text: "Hello world", streaming: false });
  });

  it("never duplicates rows when events replay after a reconnect", () => {
    const s = seeded();
    const item = { kind: "message", id: "dup", role: "user", author: "you", text: "x", at: NOW, streaming: false } as const;
    applyBatch(s, [
      { kind: "orc.item", projectId: "lawh", item },
      { kind: "orc.item", projectId: "lawh", item },
    ]);
    expect(s.threads["lawh"]?.filter((i) => i.id === "dup")).toHaveLength(1);
  });

  it("renders a silent steer as an intervention card on the main orc thread", () => {
    const s = seeded();
    const card: InterventionItem = {
      kind: "intervention",
      id: "iv-x",
      subThreadId: "st-kimi",
      agent: "kimi",
      userText: "yes, widen to 33 ms",
      agentReply: "ok",
      at: NOW,
      silent: true,
      orcTokens: 0,
    };
    applyBatch(s, [{ kind: "steer.mirrored", projectId: "tamma-desktop", card }]);
    expect(s.threads["tamma-desktop"]?.at(-1)).toEqual(card);
  });

  it("emits auto-open attention for Lawh decisions, previews and simulators", () => {
    const s = seeded();
    const effects = applyBatch(s, [
      { kind: "lawh.decision", decision: { id: "d9", projectId: "lawh", title: "t", summary: "s", url: "https://x.invalid", status: "pending", at: NOW, severity: "normal", options: [], myVote: null, lockedOption: null } },
      { kind: "preview.started", preview: { url: "http://localhost:5173", port: 5173, status: "ready" } },
      { kind: "simulator.booted", simulator: { name: "iPhone 17", platform: "ios", status: "booted" } },
    ]);
    expect(effects.filter((e) => e.type === "attention")).toEqual([
      { type: "attention", tab: "lawh" },
      { type: "attention", tab: "browser" },
      { type: "attention", tab: "simulator" },
    ]);
    // D6-6: a new pending decision is also announced to screen readers.
    expect(effects.filter((e) => e.type === "announce")).toEqual([{ type: "announce", family: "decision", params: { title: "t", state: "pending" } }]);
  });

  it("routes shell events to effects without touching daemon state", () => {
    const s = seeded();
    const effects = applyBatch(s, [
      { kind: "shell.menu", action: "settings" },
      { kind: "shell.deep_link", route: { route: "new", prefill: { prompt: "hi" } }, requiresConfirmation: true },
      { kind: "shell.deep_link_rejected", code: "DEEPLINK.UNKNOWN_ROUTE", message: "unknown route 'x'" },
      { kind: "shell.lifecycle", state: "background" },
    ]);
    expect(effects.map((e) => e.type)).toEqual(["menu", "route", "notice"]);
    expect(s.lifecycle).toBe("background");
  });

  it("caps sub-thread scrollback in the renderer", () => {
    const s = seeded();
    const lines: DaemonEvent[] = Array.from({ length: MAX_SUBTHREAD_LINES + 10 }, (_, i) => ({
      kind: "subthread.line",
      subThreadId: "st-astra",
      line: { id: `l${i}`, who: "agent", text: String(i), at: NOW },
    }));
    applyBatch(s, lines);
    const sub = s.subThreads.find((x) => x.id === "st-astra");
    expect(sub?.lines).toHaveLength(MAX_SUBTHREAD_LINES);
    expect(sub?.lines.at(-1)?.id).toBe(`l${MAX_SUBTHREAD_LINES + 9}`);
  });
});
