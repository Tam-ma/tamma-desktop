import { afterEach, expect, it, vi } from "vitest";
import { applyBatch, initialDaemonState } from "../../lib/stores/reducer";
import { DemoTransport } from "./demo-transport";

afterEach(() => { vi.useRealTimers(); });

it("switches the displayed account at its quota threshold and switches back on recovery", async () => {
  vi.useFakeTimers();
  const state = initialDaemonState();
  const transport = new DemoTransport({ autoplay: true });
  const stop = await transport.subscribe(event => applyBatch(state, [event]));
  try {
    const primary = state.accounts.find(a => a.status === "active")!;
    const standby = state.accounts.find(a => a.status === "standby")!;
    const ticks = state.config.switching.failoverAtPct - primary.live.pct! + 1;
    const lines = state.subThreads.reduce((n, s) => n + s.lines.length, 0);
    vi.advanceTimersByTime(ticks * 4000);
    expect(state.accounts.find(a => a.id === primary.id)?.status).toBe("exhausted");
    expect(state.accounts.find(a => a.status === "active")?.id).toBe(standby.id);
    expect(state.failover.at(-1)).toMatchObject({ from: primary.id, to: standby.id, reason: "exhausted" });
    expect(state.subThreads.reduce((n, s) => n + s.lines.length, 0)).toBeGreaterThan(lines);
    vi.advanceTimersByTime(3 * 4000);
    expect(state.accounts.find(a => a.status === "active")).toMatchObject({ id: primary.id, live: { pct: 4 } });
    expect(state.failover.at(-1)).toMatchObject({ from: standby.id, to: primary.id, reason: "recovered" });
    stop();
    vi.advanceTimersByTime(4000);
    expect(state.accounts.find(a => a.id === primary.id)?.live.pct).toBe(4);
  } finally { transport.close(); }
});

it("assembles one complete demo reply and records the task selected for the next turn", async () => {
  vi.useFakeTimers();
  const state = initialDaemonState();
  const transport = new DemoTransport({ replyDelayMs: 10 });
  await transport.subscribe(event => applyBatch(state, [event]));
  try {
    const project = state.projects.find(p => !p.scratch)!;
    const task = state.tasks.find(t => t.status === "todo" || t.status === "backlog")!;
    await transport.request("daemon_call", { op: { op: "orc_chat", project_id: project.id, command_id: "question", text: "  Check the plan  " } });
    expect(state.threads[project.id]?.at(-1)).toMatchObject({ id: "question", text: "Check the plan" });
    vi.advanceTimersByTime(10);
    expect(state.threads[project.id]?.at(-1)).toMatchObject({ role: "orc", text: "", streaming: true });
    vi.runAllTimers();
    expect(state.threads[project.id]?.at(-1)).toMatchObject({ role: "orc", streaming: false,
      text: "Acknowledged. I'll fold that into the current plan and report back here." });
    await transport.request("task_focus", { taskId: task.id, projectId: project.id });
    expect(state.tasks.find(t => t.id === task.id)?.status).toBe("in_progress");
    expect(state.threads[project.id]?.at(-1)).toMatchObject({ kind: "divider", taskId: task.id });
    vi.runAllTimers();
    expect(state.threads[project.id]?.at(-1)).toMatchObject({ role: "orc", text: expect.stringContaining(task.title) });
  } finally { transport.close(); }
});
