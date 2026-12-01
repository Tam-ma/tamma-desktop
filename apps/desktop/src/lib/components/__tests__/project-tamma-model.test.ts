import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { Project } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import ProjectsSection from "../settings/ProjectsSection.svelte";

const project = (id: string, name: string): Project => ({
  id, name, registered: true, scratch: false, branch: null, pr: null, status: "idle",
  currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false,
});

function resetStore(): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
}

const ACCOUNTS = {
  accounts: [
    { instance_id: "claude-1", account: "work", vendor: "claude", driver: "claude", billing: "subscription", enabled: true, models: ["sonnet", "haiku"] },
    { instance_id: "codex-1", vendor: "codex", driver: "codex", billing: "subscription", enabled: true, models: ["gpt-6-luna"] },
  ],
};
const GLOBAL = [{ instance_id: "claude-1", model: "sonnet" }, { instance_id: "codex-1", model: "gpt-6-luna" }];

describe("each project chats with its own Tamma model", () => {
  let sent: DaemonOp[];
  let own: Record<string, { instance_id: string; model: string }[]>;

  beforeEach(() => {
    resetStore();
    sent = [];
    own = {};
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd !== "daemon_call") return [] as never;
      const op = (args as { op: DaemonOp }).op;
      sent.push(op);
      switch (op.op) {
        case "provider_account_list": return ACCOUNTS as never;
        case "routing_order_get": {
          const mine = op.project_id ? own[op.project_id] : undefined;
          return (mine
            ? { chain: { id: `desktop-orchestrator@${op.project_id}`, scope: { role: op.role, project: op.project_id }, entries: mine } }
            : { chain: { id: "desktop-orchestrator", scope: { role: op.role }, entries: GLOBAL } }) as never;
        }
        case "project_tamma_model_set": own[op.project_id] = op.entries; return { revision: 1 } as never;
        case "project_tamma_model_clear": delete own[op.project_id]; return { removed: true } as never;
        default: return {} as never;
      }
    });
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetStore();
  });

  it("puts the chosen model first, keeps the global order as fallback, and can follow Settings again", async () => {
    daemon.state.projects = [project("shop", "Shop"), project("farm", "Farm")];
    own["farm"] = [{ instance_id: "codex-1", model: "gpt-6-luna" }];
    render(ProjectsSection, { show: "projects" });

    const pickers = await screen.findAllByTestId("project-tamma-model");
    expect(pickers).toHaveLength(2);
    await waitFor(() => expect((pickers[1] as HTMLSelectElement).value).toBe("codex-1\u0000gpt-6-luna"));
    expect((pickers[0] as HTMLSelectElement).value).toBe("");

    await userEvent.selectOptions(pickers[0]!, "claude-1\u0000haiku");
    await waitFor(() => expect(own["shop"]).toBeDefined());
    expect(own["shop"]).toEqual([{ instance_id: "claude-1", model: "haiku" }, ...GLOBAL]);
    expect(sent.find((op) => op.op === "project_tamma_model_set")).toMatchObject({ project_id: "shop" });

    await userEvent.selectOptions(pickers[1]!, "");
    await waitFor(() => expect(own["farm"]).toBeUndefined());
    expect(sent.some((op) => op.op === "project_tamma_model_clear" && op.project_id === "farm")).toBe(true);
  });

  it("the message box shows the active project's model", async () => {
    daemon.state.projects = [project("shop", "Shop"), project("farm", "Farm")];
    own["farm"] = [{ instance_id: "codex-1", model: "gpt-6-luna" }];
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    expect(daemon.chatProvider).toContain("work");

    daemon.selectProject("farm");
    await waitFor(() => expect(sent.some((op) => op.op === "routing_order_get" && op.project_id === "farm")).toBe(true));
    await waitFor(() => expect(daemon.chatProvider).toMatch(/codex/i));
  });
});
