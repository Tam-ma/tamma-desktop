/**
 * #245: `project.jev_reasoning` is a normal project setting. Settings → Projects shows
 * each registered project's switch with its stored value, and turning it sends the
 * project id and the new value only (no repository path), as `tamma unattended
 * jev-reasoning` does.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { en } from "../../i18n/catalog.en";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { Project } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import ProjectsSection from "../settings/ProjectsSection.svelte";

const project = (id: string, name: string, registered = true): Project => ({
  id, name, registered, scratch: false, branch: null, pr: null, status: "idle",
  currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false,
});

function resetStore(): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
}

describe("Settings → Projects: Jev reasoning", () => {
  let sent: DaemonOp[];
  let stored: Record<string, boolean>;
  let refuse: string | null;

  beforeEach(() => {
    resetStore();
    sent = [];
    stored = { farm: true };
    refuse = null;
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd !== "daemon_call") return [] as never;
      const op = (args as { op: DaemonOp }).op;
      sent.push(op);
      switch (op.op) {
        case "project_jev_reasoning_get":
          return { project_id: op.project_id, enabled: stored[op.project_id] ?? false } as never;
        case "project_jev_reasoning_set":
          if (refuse) throw new Error(refuse);
          stored[op.project_id] = op.enabled;
          return { project_id: op.project_id, enabled: op.enabled, generation: 2 } as never;
        default:
          return {} as never;
      }
    });
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetStore();
  });

  it("shows each registered project's stored value and turns it on and off", async () => {
    daemon.state.projects = [project("shop", "Shop"), project("farm", "Farm"), project("draft", "Draft", false)];
    render(ProjectsSection, { show: "projects" });

    const shop = await screen.findByTestId("project-jev-reasoning-shop");
    const farm = screen.getByTestId("project-jev-reasoning-farm");
    expect(screen.queryByTestId("project-jev-reasoning-draft")).toBeNull();
    expect(shop).toHaveAccessibleName(en["project.jevReasoningLabel"].replace("{name}", "Shop"));
    expect(shop).toHaveAccessibleDescription(en["project.jevReasoningHint"]);
    await waitFor(() => expect(farm).toBeChecked());
    expect(shop).not.toBeChecked();

    await userEvent.click(shop);
    await waitFor(() => expect(stored["shop"]).toBe(true));
    expect(shop).toBeChecked();
    const set = sent.find((op) => op.op === "project_jev_reasoning_set");
    // Only the project id and the value: Desktop never sends a repository path for it.
    expect(set).toEqual({ op: "project_jev_reasoning_set", project_id: "shop", enabled: true });

    await userEvent.click(farm);
    await waitFor(() => expect(stored["farm"]).toBe(false));
    await waitFor(() => expect(farm).not.toBeChecked());
  });

  it("a refused change shows the reason and keeps the stored value", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    refuse = "only Tamma Desktop can turn Jev reasoning on or off for a project";
    render(ProjectsSection, { show: "projects" });
    const shop = await screen.findByTestId("project-jev-reasoning-shop");
    await userEvent.click(shop);
    expect(await screen.findByRole("alert")).toHaveTextContent(refuse);
    await waitFor(() => expect(shop).not.toBeChecked());
    expect(stored["shop"]).toBeUndefined();
  });
});
