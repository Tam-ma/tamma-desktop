import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ROUTING_ROLE, settingsOrders, type ModelChoice } from "../../config/settings-routing";
import { DEFAULT_CONFIG, TASK_KINDS, cloneConfig } from "../../config/studio";
import { daemon } from "../../stores/daemon.svelte";
import { asStudioConfig } from "../../stores/projection";
import { applyEvent, initialDaemonState } from "../../stores/reducer";
import ProjectsSection from "../settings/ProjectsSection.svelte";
import ConfigStudio from "../views/ConfigStudio.svelte";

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
    vi.spyOn(daemon, "call").mockRejectedValueOnce(new Error("Folder picker closed"));

    render(ProjectsSection, { props: { show: "projects" } });
    await userEvent.click(screen.getByRole("button", { name: "Add project…" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Folder picker closed");

    cleanup();
    resetDaemon(false);
    render(ProjectsSection, { props: { show: "projects" } });
    expect(screen.getByRole("button", { name: "Add project…" })).toBeDisabled();
  });
});

describe("Models for each task covers every workflow stage and role", () => {
  beforeEach(() => resetDaemon(true));
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetDaemon(false);
  });

  it("renders a row for every workflow stage and emits routing chains for every role", async () => {
    const choices: ModelChoice[] = [
      { key: "claude/haiku", vendor: "claude", instance_id: "claude-1", model: "haiku" },
      { key: "codex/gpt-6-luna", vendor: "codex", instance_id: "codex-1", model: "gpt-6-luna" },
    ];
    const config = cloneConfig(DEFAULT_CONFIG);
    for (const kind of TASK_KINDS) {
      config.tasks[kind] = kind === "review" ? ["codex/gpt-6-luna"] : ["claude/haiku"];
    }

    const orders = settingsOrders(config, choices);
    const byRole = Object.fromEntries(orders.map((o) => [o.role, o.entries]));
    for (const role of [
      "researcher",
      "analyst",
      "triager",
      "planner",
      "architect",
      "tester",
      "implementer",
      "debugger",
      "orchestrator",
      "tech-writer",
    ]) {
      expect(byRole[role], `missing chain for role ${role}`).toEqual([{ instance_id: "claude-1", model: "haiku" }]);
    }
    expect(byRole["reviewer"]).toEqual([{ instance_id: "codex-1", model: "gpt-6-luna" }]);
    expect(Object.keys(ROUTING_ROLE)).toEqual([...TASK_KINDS]);

    // Backwards compatibility: an older 5-key persisted studio config upgrades cleanly.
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

    // UI shows every stage row in "Models for each task".
    daemon.choices = choices;
    daemon.state.config = config;
    vi.spyOn(daemon, "loadStudio").mockResolvedValue();
    vi.spyOn(daemon, "call").mockResolvedValue({ revision: 1, automatic: false, chain: { entries: [] } });
    render(ConfigStudio, { props: { page: "task-models" } });
    await waitFor(() => expect(screen.getByTestId("priority-research")).toBeInTheDocument());
    for (const kind of ["research", "clarity", "planning", "testing", "coding", "review", "debug", "chat", "docs"] as const) {
      expect(screen.getByTestId(`priority-${kind}`)).toBeInTheDocument();
    }
  });
});
