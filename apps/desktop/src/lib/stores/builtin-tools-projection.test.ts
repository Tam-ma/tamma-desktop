import { describe, expect, it } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents, PROJECTED_TYPES } from "./projection";
import { initialDaemonState } from "./reducer";

let seqNo = 0;
function ev(type: string, payload: Record<string, unknown>): StoredEvent {
  seqNo += 1;
  return {
    seq: String(seqNo),
    event_id: `ev-${seqNo}`,
    type,
    schema_version: 1,
    recorded_at: "2026-11-30T12:00:00Z",
    correlation_id: `corr-${seqNo}`,
    payload,
    tags: [],
  };
}

const FORBIDDEN = /orchestrator|\borc\b|daemon|tammad|brain/i;

describe("Tamma's built-in tools in the project thread", () => {
  it("subscribes to tool, wake-up and interruption events", () => {
    for (const ty of ["ORC.BUILTIN_TOOL.COMPLETED", "ORC.TRIGGER.RECEIVED", "ORC.TRIGGER.INTERRUPTED"]) {
      expect(PROJECTED_TYPES).toContain(ty);
    }
  });

  it("labels Tamma's own tool calls and a held call that needs the person's OK", () => {
    const state = initialDaemonState();
    applyStoredEvents(
      state,
      [
        ev("ORC.TOOL.COMPLETED", { projectId: "shop", tool: "issue.read" }),
        ev("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "shop", tool: "issue.update" }),
        ev("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "shop", tool: "worktree.remove" }),
        ev("ORC.TOOL.COMPLETED", { projectId: "shop", tool: "wake.schedule" }),
        ev("ORC.TOOL.COMPLETED", { projectId: "shop", tool: "issue.work" }),
        ev("ORC.TOOL.COMPLETED", { projectId: "shop", tool: "providers.models" }),
        ev("ORC.TOOL.COMPLETED", { projectId: "shop", tool: "chat.history" }),
        ev("ORC.TOOL.COMPLETED", { projectId: "shop", tool: "thread.history" }),
      ],
      false,
      [],
    );
    const labels = (state.threads["shop"] ?? []).map((i) => ("label" in i ? i.label : ""));
    expect(labels).toEqual([
      "Tamma read an issue",
      "Needs your OK",
      "Working copy kept",
      "Tamma scheduled a wake-up",
      "Tamma started work on an issue",
      "Tamma checked available models",
      "Tamma read project chat history",
      "Tamma read thread history",
    ]);
    for (const l of labels) expect(l).not.toMatch(FORBIDDEN);
  });

  it("shows agents' and your tool calls once, and Tamma's own only through its chat activity", () => {
    const state = initialDaemonState();
    applyStoredEvents(
      state,
      [
        ev("ORC.BUILTIN_TOOL.COMPLETED", { projectId: "shop", tool: "issue.update", caller: "agent" }),
        ev("ORC.BUILTIN_TOOL.COMPLETED", { projectId: "shop", tool: "watch.cancel", caller: "person" }),
        ev("ORC.BUILTIN_TOOL.COMPLETED", { projectId: "shop", tool: "issue.read", caller: "tamma" }),
      ],
      false,
      [],
    );
    const labels = (state.threads["shop"] ?? []).map((i) => ("label" in i ? i.label : ""));
    expect(labels).toEqual(["An agent updated an issue", "You cancelled a watcher"]);
  });

  it("explains wake-ups in plain words, including late and interrupted ones", () => {
    const state = initialDaemonState();
    applyStoredEvents(
      state,
      [
        ev("ORC.TRIGGER.RECEIVED", { projectId: "shop", kind: "wake", label: "Nightly check", late: true }),
        ev("ORC.TRIGGER.RECEIVED", { projectId: "shop", kind: "file", label: "Docs" }),
        ev("ORC.TRIGGER.INTERRUPTED", { projectId: "shop", messageId: "m1" }),
      ],
      false,
      [],
    );
    const items = state.threads["shop"] ?? [];
    expect(items[0]).toMatchObject({
      label: "Scheduled wake-up",
      details: ["Nightly check", "Ran late: Tamma was offline at the scheduled time"],
    });
    expect(items[1]).toMatchObject({ label: "Watched files changed", details: ["Docs"] });
    expect(items[2]).toMatchObject({ label: "A wake-up was interrupted by a restart and was not repeated" });
    for (const i of items) expect("label" in i ? i.label : "").not.toMatch(FORBIDDEN);
  });
});
