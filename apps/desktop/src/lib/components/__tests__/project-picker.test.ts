import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ROUTING_ROLE, type ModelChoice } from "../../config/settings-routing";
import { DEFAULT_CONFIG, TASK_KINDS, cloneConfig, toToml } from "../../config/studio";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import { asStudioConfig } from "../../stores/projection";
import { applyEvent, initialDaemonState } from "../../stores/reducer";
import ProjectsSection from "../settings/ProjectsSection.svelte";

function resetDaemon(live = true): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = live ? "connected" : "idle";
  daemon.state.live = live
    ? { state: "connected", daemon: null, reason: null }
    : { state: "disconnected", daemon: null, reason: "offline" };
}

describe("Add project… picker button flow", () => {
  beforeEach(() => resetDaemon(true));
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetDaemon(false);
  });

  it("calls project_add and renders the registered project when a folder is picked", async () => {
    const callSpy = vi.spyOn(daemon, "call").mockImplementation(async (op) => {
      if (op.op === "project_add") {
        applyEvent(
          daemon.state,
          {
            kind: "tammad.events",
            reset: false,
            highWater: "1",
            events: [
              {
                seq: "1",
                event_id: "ev-proj-1",
                type: "PROJECT.REGISTRATION.RECORDED",
                schema_version: 1,
                recorded_at: "2026-11-30T12:00:00Z",
                correlation_id: "c-1",
                payload: { projectId: "shop-utils", name: "shop-utils", branch: "main", registered: true },
                tags: [],
              },
            ],
          },
          [],
        );
        return { project_id: "shop-utils", name: "shop-utils" };
      }
      return {};
    });

    render(ProjectsSection, { props: { show: "projects" } });
    const addBtn = screen.getByRole("button", { name: "Add project…" });
    expect(addBtn).toBeEnabled();

    await userEvent.click(addBtn);

    expect(callSpy).toHaveBeenCalledWith({ op: "project_add" });
    const list = screen.getByTestId("projects-list");
    expect(await within(list).findByText("shop-utils")).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("does nothing and shows no error when the user cancels the folder picker", async () => {
    const callSpy = vi.spyOn(daemon, "call").mockResolvedValue(null);

    render(ProjectsSection, { props: { show: "projects" } });
    await userEvent.click(screen.getByRole("button", { name: "Add project…" }));

    expect(callSpy).toHaveBeenCalledWith({ op: "project_add" });
    expect(within(screen.getByTestId("projects-list")).getByText("No registered projects.")).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("surfaces picker or daemon errors cleanly and disables the button when offline", async () => {
    vi.spyOn(daemon, "call").mockImplementation(async (op) => {
      if (op.op === "project_add") throw new Error("Folder picker closed");
      return { enabled: true, projects: {} };
    });

    render(ProjectsSection, { props: { show: "projects" } });
    await userEvent.click(screen.getByRole("button", { name: "Add project…" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Folder picker closed");

    cleanup();
    resetDaemon(false);
    render(ProjectsSection, { props: { show: "projects" } });
    expect(screen.getByRole("button", { name: "Add project…" })).toBeDisabled();
  });
});

describe("Settings never changes who does each kind of work", () => {
  beforeEach(() => resetDaemon(true));
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetDaemon(false);
  });

  it("upgrades an older saved settings file with every workflow stage", () => {
    const legacy = {
      preset: "custom",
      autonomy: 75,
      switching: { autoWithinTier: true, autoReturnOnRecovery: true, failoverAtPct: 90 },
      review: { humanOnBreaking: true, minApprovals: 1 },
      tasks: {
        planning: ["claude/haiku"],
        coding: ["claude/haiku"],
        review: ["codex/gpt-6-luna"],
        testing: ["claude/haiku"],
        docs: ["claude/haiku"],
      },
      roles: {},
    };
    const upgraded = asStudioConfig(legacy);
    expect(upgraded).not.toBeNull();
    expect(upgraded?.tasks.research).toEqual(["claude/haiku"]);
    expect(upgraded?.tasks.clarity).toEqual(["claude/haiku"]);
    expect(upgraded?.tasks.debug).toEqual(["claude/haiku"]);
    expect(upgraded?.tasks.chat).toEqual(["claude/haiku"]);
    expect(Object.keys(ROUTING_ROLE)).toEqual([...TASK_KINDS]);
  });

  it("saving a threshold sends only how switching works, never a ranking or rules", async () => {
    const choices: ModelChoice[] = [
      { key: "claude/haiku", vendor: "claude", instance_id: "claude-1", model: "haiku" },
      { key: "codex/gpt-6-luna", vendor: "codex", instance_id: "codex-1", model: "gpt-6-luna" },
    ];
    const config = cloneConfig(DEFAULT_CONFIG);
    for (const kind of TASK_KINDS) config.tasks[kind] = ["claude/haiku"];
    config.autonomy = daemon.state.autonomy;
    daemon.choices = choices;
    daemon.state.config = config;
    const sent: DaemonOp[] = [];
    vi.spyOn(daemon, "loadStudio").mockResolvedValue();
    vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
      sent.push(op);
      if (op.op === "config_validate") return { valid: true, diagnostics: [] };
      if (op.op === "config_resolve") return { generation: 0 };
      return {};
    });
    // A stale copy of the old per-task orders and rules travels with the save: neither is sent.
    const next = cloneConfig(config);
    next.switching.failoverAtPct = 70;
    next.switching.autoReturnOnRecovery = false;
    next.tasks.review = ["codex/gpt-6-luna"];
    next.roles.reviewer = { allow: [], deny: ["claude"] };
    await daemon.applyConfig(next, 3, toToml(next));
    const routing = sent.filter((op) => op.op !== "config_validate" && op.op !== "config_resolve" && op.op !== "config_set_local");
    expect(routing).toEqual([
      { op: "routing_switching_set", expected_revision: 3, threshold: 70, within_tier: next.switching.autoWithinTier, switch_back: false },
    ]);

    // Nothing about switching changed: nothing routing-related is sent at all.
    sent.length = 0;
    daemon.state.config = cloneConfig(next);
    const rulesOnly = cloneConfig(next);
    rulesOnly.roles.reviewer = { allow: ["codex"], deny: [] };
    await daemon.applyConfig(rulesOnly, 3, toToml(rulesOnly));
    expect(sent.map((op) => op.op)).not.toContain("roles_set");
    expect(sent.map((op) => op.op)).not.toContain("routing_switching_set");
  });
});
