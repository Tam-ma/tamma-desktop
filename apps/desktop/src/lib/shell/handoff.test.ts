import { describe, expect, it } from "vitest";
import { DaemonStore } from "../stores/daemon.svelte";
import { UiStore } from "../stores/ui.svelte";
import type { Project } from "../ipc/types";
import { applyWorkflowRoute } from "./actions";
import { attachArgv, attachCommand, handoffRoute, isHandoffId, placementFor } from "./handoff";

const project = (id: string, name = id): Project => ({ id, name, scratch: false, branch: null, pr: null, status: "running", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }) as Project;

describe("handoff grammar", () => {
  it("mirrors the native deep-link id rules", () => {
    for (const ok of ["wf-1", "wf.a_b-c", "A".repeat(128)]) expect(isHandoffId(ok), ok).toBe(true);
    for (const bad of ["", "-x", "a b", "a/../b", "a..b", "wf;rm", "$(x)", "A".repeat(129)]) expect(isHandoffId(bad), bad).toBe(false);
  });

  it("builds the canonical CLI → Desktop link", () => {
    expect(handoffRoute("wf-1", 42, "diff")).toBe("tamma://workflow/wf-1?cursor=42&tab=diff");
    expect(() => handoffRoute("wf-1", -1)).toThrow();
    expect(() => handoffRoute("wf-1", 1.5)).toThrow();
    expect(() => handoffRoute("a b", 1)).toThrow();
  });

  it("produces a direct, metacharacter-free attach argv", () => {
    expect(attachArgv("wf-1", 9, "term-2")).toEqual(["tamma", "attach", "wf-1", "--cursor", "9", "--pty", "term-2"]);
    expect(attachCommand("wf-1")).toBe("tamma attach wf-1");
    expect(() => attachArgv("wf-1; rm -rf /")).toThrow();
    expect(() => attachArgv("wf-1", 1, "`x`")).toThrow();
  });

  it("maps canvas modes to panes", () => {
    expect(placementFor("diff")).toEqual({ right: "diff" });
    expect(placementFor("pr")).toEqual({ right: "diff" });
    expect(placementFor("lawh")).toEqual({ right: "lawh" });
    expect(placementFor("terminal")).toEqual({ dock: "terminal" });
    expect(placementFor("thread")).toEqual({});
  });
});

describe("inbound workflow handoff", () => {
  function setup(): { daemon: DaemonStore; ui: UiStore } {
    const daemon = new DaemonStore();
    daemon.state.projects = [project("wf-1", "Fix retry loop"), project("wf-2")];
    daemon.state.activeProjectId = "wf-2";
    daemon.state.threads = { "wf-1": [{ kind: "message", id: "m1", role: "orc", author: "orc", text: "hi", at: 1, streaming: false }] };
    return { daemon, ui: new UiStore(null) };
  }

  it("focuses the exact workflow, cursor and mode without touching the stream", () => {
    const { daemon, ui } = setup();
    ui.view = "tasks";
    const before = JSON.stringify(daemon.state.threads);
    expect(applyWorkflowRoute({ route: "workflow", workflowId: "wf-1", view: "thread", cursor: 41, tab: "diff" }, daemon, ui, 1000)).toBe(true);
    expect(daemon.state.activeProjectId).toBe("wf-1");
    expect(ui.view).toBe("orc");
    expect(ui.rightOpen).toBe(true);
    expect(ui.rightTab).toBe("diff");
    expect(ui.handoff).toEqual({ workflowId: "wf-1", cursor: 41, tab: "diff", at: 1000 });
    // No duplicated turns, no new workflow: the projection is untouched.
    expect(JSON.stringify(daemon.state.threads)).toBe(before);
    expect(daemon.state.projects).toHaveLength(2);
  });

  it("opens the terminal dock for tab=terminal and keeps legacy /pr routes", () => {
    const { daemon, ui } = setup();
    applyWorkflowRoute({ route: "workflow", workflowId: "wf-1", view: "thread", tab: "terminal" }, daemon, ui);
    expect(ui.dockPanel).toBe("terminal");
    applyWorkflowRoute({ route: "workflow", workflowId: "wf-1", view: "pr" }, daemon, ui);
    expect(ui.rightTab).toBe("diff");
    expect(ui.handoff?.cursor).toBeNull();
  });

  it("rejects unknown workflows without changing focus", () => {
    const { daemon, ui } = setup();
    expect(applyWorkflowRoute({ route: "workflow", workflowId: "wf-404", view: "thread", cursor: 3 }, daemon, ui)).toBe(false);
    expect(daemon.state.activeProjectId).toBe("wf-2");
    expect(ui.handoff).toBeNull();
    expect(ui.notice?.level).toBe("error");
  });
});
