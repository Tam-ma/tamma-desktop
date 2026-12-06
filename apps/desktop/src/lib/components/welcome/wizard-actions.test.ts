import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { loadProgress, WELCOME_STORAGE_KEY } from "../../welcome/discovery";
import WelcomeView from "./WelcomeView.svelte";

const project = {
  id: "desk", name: "Desktop", scratch: false, branch: "main", pr: null,
  status: "running" as const, currentTask: "", activeSubThreads: 0,
  pendingDecisions: 0, completed: false,
};
const click = (id: string) => fireEvent.click(screen.getByTestId(id));

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.state.projects = [project];
  ui.view = "welcome";
  localStorage.removeItem(WELCOME_STORAGE_KEY);
  vi.spyOn(daemon, "request").mockResolvedValue({ worktrees: [{ worktree_id: "feature", branch: "feat/login" }] });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  localStorage.removeItem(WELCOME_STORAGE_KEY);
  ui.closeView();
});

it("resumes past a skipped step and ignores only the selected discovery row", async () => {
  const first = render(WelcomeView);
  await click("welcome-skip");
  expect(loadProgress(localStorage).skipped).toEqual(["daemon"]);
  first.unmount();
  render(WelcomeView);
  expect(screen.getByTestId("welcome-step-repos")).toHaveAttribute("aria-current", "step");
  expect(await screen.findByTestId("discovery-wt:feature")).toHaveTextContent("feat/login");
  await click("welcome-ignore-wt:feature");
  expect(screen.queryByTestId("discovery-wt:feature")).toBeNull();
  expect(screen.getByTestId("discovery-repo:desk")).toHaveTextContent("Desktop");
  await click("welcome-next");
  expect(loadProgress(localStorage).done).toEqual(["repos"]);
  await click("welcome-sign-in");
  expect([ui.view, ui.settingsSection, ui.settingsPage]).toEqual(["preferences", "providers", "accounts"]);
});

it("promotes the selected scratch workspace into a prefilled chat", async () => {
  daemon.state.projects.push({ ...project, id: "scratch-demo", name: "Scratch sample", scratch: true });
  render(WelcomeView);
  await click("welcome-step-scratch");
  expect(screen.getByTestId("discovery-scratch")).toHaveTextContent("Scratch sample");
  await click("promote-scratch");
  expect(daemon.state.activeProjectId).toBe("scratch-demo");
  expect(ui.draftFor("scratch-demo")).toBe(i18n.t("welcome.promoteDraft"));
  expect(ui.view).toBe("orc");
  expect(loadProgress(localStorage).done).toEqual(["scratch"]);
});

it("keeps the dial editable after rejection, then advances on confirmation", async () => {
  daemon.state.actionCatalog = [
    { actionClass: "read", label: "Read files", at: 50 },
    { actionClass: "publish", label: "Publish changes", at: null },
  ];
  const commit = vi.spyOn(daemon, "setAutonomy").mockRejectedValueOnce(new Error("policy offline")).mockResolvedValueOnce(75);
  render(WelcomeView);
  await click("welcome-step-dial");
  await fireEvent.input(screen.getByTestId("welcome-dial"), { target: { value: "75" } });
  expect(screen.getByTestId("welcome-dial-effect")).toHaveTextContent("Read files");
  expect(screen.getByTestId("welcome-dial-effect")).toHaveTextContent("Publish changes");
  await click("welcome-dial-confirm");
  expect(await screen.findByText(/policy offline/)).toHaveAttribute("role", "status");
  expect(loadProgress(localStorage).done).toEqual([]);
  await click("welcome-dial-confirm");
  expect(commit).toHaveBeenLastCalledWith(75, "welcome");
  expect(screen.getByTestId("welcome-step-theme")).toHaveAttribute("aria-current", "step");
  await click("welcome-theme-dark");
  expect(screen.getByTestId("welcome-theme-dark")).toHaveAttribute("aria-checked", "true");
  expect(ui.theme).toBe("dark");
  await click("welcome-next");
  expect(loadProgress(localStorage)).toEqual({ done: ["dial", "theme"], skipped: [], finished: true });
  expect(ui.view).toBe("orc");
});

it.each([
  ["dial", "agents", "autonomy"],
  ["theme", "appearance", "theme"],
])("opens settings from the %s step", async (step, section, page) => {
  render(WelcomeView);
  await click("welcome-step-" + step);
  await click("welcome-" + step + "-settings");
  expect([ui.view, ui.settingsSection, ui.settingsPage]).toEqual(["preferences", section, page]);
});

it("skip all closes the wizard and persists completion without claiming steps", async () => {
  render(WelcomeView);
  await click("welcome-skip-all");
  expect(loadProgress(localStorage)).toEqual({ done: [], skipped: [], finished: true });
  expect(ui.view).toBe("orc");
});

it("shows a coding tool found by its own check as ready before any account exists", async () => {
  daemon.state.accounts = [];
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const op = (args as { op?: { op?: string; driver?: string } } | undefined)?.op;
    if (op?.op !== "provider_detect") return { worktrees: [] };
    const installed = op.driver === "claudeAgent";
    return {
      driver: op.driver, binary_name: "claude", installed, auth_state: "required", auth_detail: "",
      ...(installed ? { binary_path: "C:\\Users\\dev\\.local\\bin\\claude.exe", version: "2.1.337" } : {}),
      checked_at_ms: 1,
    };
  });
  render(WelcomeView);
  await click("welcome-step-providers");
  const claude = await screen.findByTestId("discovery-cli:claude");
  await vi.waitFor(() => expect(claude).toHaveAttribute("data-state", "ready"));
  expect(claude).toHaveTextContent("v2.1.337");
  expect(claude).not.toHaveTextContent("Not found");
  expect(screen.getByTestId("discovery-cli:codex")).toHaveAttribute("data-state", "missing");
  const drivers = request.mock.calls
    .map(([, args]) => (args as { op?: { op?: string; driver?: string } } | undefined)?.op)
    .filter((op) => op?.op === "provider_detect")
    .map((op) => op?.driver);
  expect(drivers).toContain("claudeAgent");
  expect(drivers).toContain("acpRegistry:kimi-code");
});
