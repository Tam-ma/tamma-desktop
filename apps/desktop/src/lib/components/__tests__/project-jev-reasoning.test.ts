/**
 * #245: `project.jev_reasoning` is a normal project setting. Settings → Projects shows
 * each registered project's switch with its stored value, and turning it sends the
 * project id and the new value only (no repository path), as `tamma unattended
 * jev-reasoning` does. A late read never undoes a newer change, each project is busy on
 * its own, a failed read is shown, and a change the daemon records elsewhere (the CLI)
 * reaches an open page.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { en } from "../../i18n/catalog.en";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { Project, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents, PROJECTED_TYPES } from "../../stores/projection";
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

/** A promise the test settles by hand. */
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

let seq = 1000;
function changed(projectId: string, enabled: boolean): StoredEvent {
  seq += 1;
  return {
    seq: String(seq), event_id: `ev-${seq}`, type: "PROJECT.JEV_REASONING.CHANGED", schema_version: 1,
    recorded_at: "2026-12-03T00:00:00Z", correlation_id: `c-${seq}`,
    payload: { project_id: projectId, projectId, enabled }, tags: [{ key: "projectId", value: projectId }],
  } as StoredEvent;
}

describe("Settings → Projects: Jev reasoning", () => {
  let sent: DaemonOp[];
  let stored: Record<string, boolean>;
  let refuse: string | null;
  /** When set, the next reads / writes of a project wait for the test. */
  let holdGet: Record<string, ReturnType<typeof deferred<void>>[]>;
  let holdSet: Record<string, ReturnType<typeof deferred<void>>>;
  let failGet: string | null;

  beforeEach(() => {
    resetStore();
    sent = [];
    stored = { farm: true };
    refuse = null;
    holdGet = {};
    holdSet = {};
    failGet = null;
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd !== "daemon_call") return [] as never;
      const op = (args as { op: DaemonOp }).op;
      sent.push(op);
      switch (op.op) {
        case "project_jev_reasoning_get": {
          const value = stored[op.project_id] ?? false;
          const gate = holdGet[op.project_id]?.shift();
          if (gate) await gate.promise;
          if (failGet) throw new Error(failGet);
          return { project_id: op.project_id, enabled: value } as never;
        }
        case "project_jev_reasoning_set": {
          const gate = holdSet[op.project_id];
          if (gate) await gate.promise;
          if (refuse) throw new Error(refuse);
          stored[op.project_id] = op.enabled;
          return { project_id: op.project_id, enabled: op.enabled, generation: 2 } as never;
        }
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

  const gets = (id: string) => sent.filter((op) => op.op === "project_jev_reasoning_get" && op.project_id === id).length;

  it("shows each registered project's stored value and turns it on and off", async () => {
    daemon.state.projects = [project("shop", "Shop"), project("farm", "Farm"), project("draft", "Draft", false)];
    render(ProjectsSection, { show: "projects" });

    const shop = await screen.findByTestId("project-jev-reasoning-shop");
    const farm = screen.getByTestId("project-jev-reasoning-farm");
    expect(screen.queryByTestId("project-jev-reasoning-draft")).toBeNull();
    expect(shop).toHaveAccessibleName(en["project.jevReasoningLabel"].replace("{name}", "Shop"));
    expect(shop).toHaveAccessibleDescription(en["project.jevReasoningHint"]);
    await waitFor(() => expect(farm).toBeChecked());
    await waitFor(() => expect(shop).toBeEnabled());
    expect(shop).not.toBeChecked();

    await userEvent.click(shop);
    await waitFor(() => expect(stored["shop"]).toBe(true));
    await waitFor(() => expect(shop).toBeChecked());
    const set = sent.find((op) => op.op === "project_jev_reasoning_set");
    // Only the project id and the value: Desktop never sends a repository path for it.
    expect(set).toEqual({ op: "project_jev_reasoning_set", project_id: "shop", enabled: true });

    await userEvent.click(farm);
    await waitFor(() => expect(stored["farm"]).toBe(false));
    await waitFor(() => expect(farm).not.toBeChecked());
  });

  it("stays disabled until its first read answers", async () => {
    const first = deferred<void>();
    holdGet["shop"] = [first];
    daemon.state.projects = [project("shop", "Shop")];
    render(ProjectsSection, { show: "projects" });
    const shop = await screen.findByTestId("project-jev-reasoning-shop");
    expect(shop).toBeDisabled();
    first.resolve();
    await waitFor(() => expect(shop).toBeEnabled());
  });

  it("a read that answers after a newer change never undoes it", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    render(ProjectsSection, { show: "projects" });
    const shop = await screen.findByTestId("project-jev-reasoning-shop");
    await waitFor(() => expect(shop).toBeEnabled());

    // A status update re-renders the list and starts a read of the old value (off)...
    const late = deferred<void>();
    holdGet["shop"] = [late];
    daemon.state.projects = [{ ...project("shop", "Shop"), status: "running" }, project("farm", "Farm")];
    await waitFor(() => expect(gets("shop")).toBe(2));
    // ...the person turns it on, and that change answers first...
    await userEvent.click(shop);
    await waitFor(() => expect(stored["shop"]).toBe(true));
    await waitFor(() => expect(shop).toBeChecked());
    // ...then the late read answers "off": it is dropped.
    late.resolve();
    await new Promise((r) => setTimeout(r, 20));
    expect(shop).toBeChecked();
  });

  it("each project is busy on its own", async () => {
    daemon.state.projects = [project("shop", "Shop"), project("farm", "Farm")];
    render(ProjectsSection, { show: "projects" });
    const shop = await screen.findByTestId("project-jev-reasoning-shop");
    const farm = screen.getByTestId("project-jev-reasoning-farm");
    await waitFor(() => expect(shop).toBeEnabled());
    await waitFor(() => expect(farm).toBeEnabled());

    const shopWrite = deferred<void>();
    const farmWrite = deferred<void>();
    holdSet["shop"] = shopWrite;
    holdSet["farm"] = farmWrite;
    await userEvent.click(shop);
    await waitFor(() => expect(shop).toBeDisabled());
    await userEvent.click(farm);
    await waitFor(() => expect(farm).toBeDisabled());
    // Starting farm's change does not free shop's switch while shop's is in flight.
    expect(shop).toBeDisabled();
    shopWrite.resolve();
    await waitFor(() => expect(shop).toBeEnabled());
    // Finishing shop's change does not free farm's.
    expect(farm).toBeDisabled();
    farmWrite.resolve();
    await waitFor(() => expect(farm).toBeEnabled());
    expect(sent.filter((op) => op.op === "project_jev_reasoning_set")).toHaveLength(2);
  });

  it("shows a failed read instead of off, and reads again on request", async () => {
    failGet = "the daemon is restarting";
    daemon.state.projects = [project("farm", "Farm")];
    render(ProjectsSection, { show: "projects" });
    const error = await screen.findByTestId("project-jev-reasoning-error-farm");
    expect(error).toHaveTextContent("the daemon is restarting");
    const farm = screen.getByTestId("project-jev-reasoning-farm");
    expect(farm).toBeDisabled();
    failGet = null;
    await userEvent.click(screen.getByTestId("project-jev-reasoning-retry-farm"));
    await waitFor(() => expect(farm).toBeChecked());
    expect(farm).toBeEnabled();
    expect(screen.queryByTestId("project-jev-reasoning-error-farm")).toBeNull();
  });

  it("a change the daemon records elsewhere (the CLI) reaches an open page", async () => {
    expect(PROJECTED_TYPES).toContain("PROJECT.JEV_REASONING.CHANGED");
    daemon.state.projects = [project("shop", "Shop")];
    render(ProjectsSection, { show: "projects" });
    const shop = await screen.findByTestId("project-jev-reasoning-shop");
    await waitFor(() => expect(shop).toBeEnabled());
    expect(shop).not.toBeChecked();

    // `tamma unattended jev-reasoning --project shop on`: the daemon stores it and records it.
    stored["shop"] = true;
    applyStoredEvents(daemon.state, [changed("shop", true)], false, []);
    await waitFor(() => expect(shop).toBeChecked());
    // The page read the daemon's value again; it never trusts the event's own value.
    stored["shop"] = false;
    applyStoredEvents(daemon.state, [changed("shop", true)], false, []);
    await waitFor(() => expect(shop).not.toBeChecked());
  });

  it("a refused change shows the reason and keeps the stored value", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    refuse = "only Tamma Desktop can turn Jev reasoning on or off for a project";
    render(ProjectsSection, { show: "projects" });
    const shop = await screen.findByTestId("project-jev-reasoning-shop");
    await waitFor(() => expect(shop).toBeEnabled());
    await userEvent.click(shop);
    expect(await screen.findByRole("alert")).toHaveTextContent(refuse);
    await waitFor(() => expect(shop).not.toBeChecked());
    expect(stored["shop"]).toBeUndefined();
  });
});
