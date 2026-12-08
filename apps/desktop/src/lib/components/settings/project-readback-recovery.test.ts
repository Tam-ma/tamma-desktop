import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import ProjectsSection from "./ProjectsSection.svelte";

beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.state.projects = [{ id: "docs", name: "Docs", scratch: false, registered: true, completed: false, branch: null, pr: null,
    status: "idle", activeSubThreads: 0, pendingDecisions: 0, currentTask: "" }];
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function host() {
  const state = { hooksRefused: true, modelWriteRefused: true, modelReadRefused: true, savedModel: "one" };
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) return {};
    switch (args.op.op) {
      case "secret_hook_status":
        if (state.hooksRefused) throw new Error("Hook status offline");
        return { enabled: false, projects: { docs: { enabled: false, state: "off" } } };
      case "project_git_status": throw new Error("Git status offline");
      case "repo_hygiene_status": throw new Error("Read unavailable");
      case "provider_account_list": return { accounts: [{ instance_id: "work", enabled: true, driver: "codex", models: ["one", "two"] }] };
      default: return {};
    }
  });
  vi.spyOn(daemon, "projectTammaModel").mockImplementation(async () => {
    if (state.modelReadRefused) throw new Error("Read unavailable");
    return { instance_id: "work", model: state.savedModel };
  });
  vi.spyOn(daemon, "setProjectTammaModel").mockImplementation(async (_id, choice) => {
    if (state.modelWriteRefused) throw new Error("Settings write refused");
    state.savedModel = choice?.model ?? "";
  });
  return state;
}

it("shows a failed hook read and enables the switch when a project update triggers a successful read", async () => {
  const state = host();
  render(ProjectsSection, { show: "projects" });
  expect(await screen.findByTestId("secret-hook-error")).toHaveTextContent("Hook status offline");
  expect(screen.getByTestId("secret-hook-global-switch")).toBeDisabled();
  state.hooksRefused = false;
  daemon.state.projects[0]!.git = true;
  await waitFor(() => expect(screen.queryByTestId("secret-hook-error")).toBeNull());
  expect(screen.getByTestId("secret-hook-global-switch")).toBeEnabled();
  expect(screen.getByTestId("secret-hook-global-switch")).not.toBeChecked();
  expect(screen.getByTestId("secret-hook-state-docs")).toHaveTextContent("Off");
});

it("leaves models selectable when the project override read fails and persists a later selection", async () => {
  const state = host();
  state.modelWriteRefused = false;
  render(ProjectsSection, { show: "projects" });
  const select = await screen.findByTestId("project-tamma-model");
  expect(select).toHaveValue("");
  await fireEvent.change(select, { target: { value: "work\0two" } });
  expect(select).toHaveValue("work\0two");
  expect(state.savedModel).toBe("two");
});

it("shows the confirmed project model after its replacement is refused", async () => {
  const state = host();
  state.modelReadRefused = false;
  render(ProjectsSection, { show: "projects" });
  const select = await screen.findByTestId("project-tamma-model");
  await waitFor(() => expect(select).toHaveValue("work\0one"));
  await fireEvent.change(select, { target: { value: "work\0two" } });
  expect(await screen.findByText("Settings write refused")).toBeVisible();
  expect(state.savedModel).toBe("one");
  expect(select).toHaveValue("work\0one");
});

it("shows the numbers of ignore rules added and files untracked after a completed repository check", async () => {
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if ("op" in args && args.op.op === "repo_hygiene_status" && args.op.project_id === "docs") {
      return { project_id: "docs", state: "done", outcome: "fixed", rules_added: 3, files_untracked: 8 };
    }
    return {};
  });
  render(ProjectsSection, { show: "projects" });
  const row = await screen.findByTestId("repo-hygiene-docs");
  await waitFor(() => expect(row).toHaveAttribute("data-outcome", "fixed"));
  expect(row).toHaveTextContent("3 rules added to .gitignore, 8 files no longer tracked. Nothing was committed.");
});

it("keeps a confirmed project model when the first model readback arrives later", async () => {
  const state = host();
  state.modelWriteRefused = false;
  let finishRead!: (value: { instance_id: string; model: string }) => void;
  vi.mocked(daemon.projectTammaModel).mockImplementation(() => new Promise(resolve => { finishRead = resolve; }));
  render(ProjectsSection, { show: "projects" });
  const select = await screen.findByTestId("project-tamma-model");
  await waitFor(() => expect(finishRead).toBeTypeOf("function"));
  await fireEvent.change(select, { target: { value: "work\0two" } });
  await waitFor(() => expect(state.savedModel).toBe("two"));
  finishRead({ instance_id: "work", model: "one" });
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(select).toHaveValue("work\0two");
});

it("keeps a confirmed project model through status updates and a failed later readback", async () => {
  const state = host();
  state.modelReadRefused = false;
  render(ProjectsSection, { show: "projects" });
  const [select] = await screen.findAllByTestId("project-tamma-model");
  await waitFor(() => expect(select).toHaveValue("work\0one"));
  const reads = vi.mocked(daemon.projectTammaModel).mock.calls.length;
  daemon.state.projects[0]!.status = "working";
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(daemon.projectTammaModel).toHaveBeenCalledTimes(reads);
  state.modelReadRefused = true;
  daemon.state.projects = [...daemon.state.projects, { ...daemon.state.projects[0]!, id: "api", name: "Api" }];
  await waitFor(() => expect(daemon.projectTammaModel).toHaveBeenCalledWith("api"));
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(select).toHaveValue("work\0one");
});

it("locks the project model while a change is saving, so a second pick can't race it", async () => {
  const state = host();
  state.modelReadRefused = false;
  let finishWrite!: () => void;
  vi.mocked(daemon.setProjectTammaModel).mockImplementation(async (_id, choice) => {
    await new Promise<void>(resolve => { finishWrite = resolve; });
    state.savedModel = choice?.model ?? "";
  });
  render(ProjectsSection, { show: "projects" });
  const select = await screen.findByTestId("project-tamma-model");
  await waitFor(() => expect(select).toHaveValue("work\0one"));
  await fireEvent.change(select, { target: { value: "work\0two" } });
  expect(select).toBeDisabled();
  await fireEvent.change(select, { target: { value: "" } });
  expect(daemon.setProjectTammaModel).toHaveBeenCalledTimes(1);
  finishWrite();
  await waitFor(() => expect(select).toBeEnabled());
  expect(state.savedModel).toBe("two");
  expect(select).toHaveValue("work\0two");
});
