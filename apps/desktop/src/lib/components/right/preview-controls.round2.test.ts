import { normalizeLawhDecision } from "../../lawh/decisions";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tick } from "svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import RightPane from "./RightPane.svelte";

afterEach(() => {
  cleanup();
  i18n.setExperimental([]);
  vi.restoreAllMocks();
  localStorage.clear();
});
it("commits preview URLs, persists the selected device and displays system-browser failures", async () => {
  Object.assign(daemon.state, initialDaemonState());
  i18n.setExperimental(["browser"]);
  ui.setRightTab("browser");
  const open = vi.spyOn(daemon, "request").mockRejectedValueOnce("No browser").mockResolvedValue(null);
  const view = render(RightPane);
  const field = screen.getByLabelText("Preview URL");
  const external = screen.getByRole("button", { name: /Open Externally/ });
  for (const [raw, url] of [
    ["localhost:4100", "http://localhost:4100"],
    ["example.invalid/notes", "https://example.invalid/notes"],
  ]) {
    await fireEvent.input(field, { target: { value: raw } });
    await fireEvent.submit(field.closest("form")!);
    expect(field).toHaveValue(url);
    await fireEvent.click(external);
    expect(open).toHaveBeenLastCalledWith("open_external", { url });
    if (raw!.startsWith("localhost")) expect(screen.getByRole("alert")).toHaveTextContent("No browser");
  }
  await fireEvent.click(screen.getByRole("button", { name: /tablet/i }));
  view.unmount();
  render(RightPane);
  expect(screen.getByLabelText("Preview URL")).toHaveValue("https://example.invalid/notes");
  expect(screen.getByRole("button", { name: /tablet/i })).toHaveAttribute("aria-pressed", "true");
});
it("updates the external simulator action as the projected platform changes", async () => {
  Object.assign(daemon.state, initialDaemonState());
  i18n.setExperimental(["simulator"]);
  ui.setRightTab("simulator");
  const open = vi.spyOn(daemon, "request").mockResolvedValue(null);
  render(RightPane);
  const external = screen.getByRole("button", { name: /Open Externally/ });
  expect(external).toBeDisabled();
  daemon.state.simulator = { name: "Emulator", platform: "android", status: "booting" };
  await tick();
  expect(screen.getByText("Android Emulator")).toBeVisible();
  expect(external).toBeDisabled();
  daemon.state.simulator = { name: "Test phone", platform: "ios", status: "booted" };
  await tick();
  expect(screen.getByTestId("simulator-frame")).toHaveTextContent("Open Externally");
  await fireEvent.click(external);
  expect(open).toHaveBeenCalledWith("open_externally", { target: { kind: "simulator" } });
});

it("switches between the projected pull request and its turn diff while retaining the local merge result", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "repo";
  daemon.state.projects = [
    {
      id: "repo",
      name: "Repo",
      branch: "work",
      status: "idle",
      scratch: false,
      currentTask: "",
      completed: false,
      activeSubThreads: 0,
      pendingDecisions: 0,
      pr: { number: 42, state: "open", checks: "failing", url: "https://github.com/example/project/pull/42" },
    },
  ];
  daemon.state.localMergeBases = { repo: "main" };
  ui.setShowDiffPrTab(true);
  ui.setRightTab("diff");
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string } };
    return op.op === "pr_read" ? { pr: { number: 42, title: "Current change", head_sha: "head123" } } : {};
  });
  render(RightPane);
  expect(screen.getByTestId("pr-card")).toHaveTextContent("checks failing");
  await fireEvent.click(screen.getByRole("tab", { name: "PR & CI" }));
  expect(await screen.findByText("#42 Current change")).toBeVisible();
  await fireEvent.click(screen.getByRole("tab", { name: "Turn" }));
  expect(screen.getByText("Merged into main locally")).toBeVisible();
  expect(screen.queryByTestId("pr-panel")).toBeNull();
});

it("keeps cached decisions available after refresh errors and opens their Reading Room", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.state.decisions = [normalizeLawhDecision({ decisionId: "cached" })!];
  vi.spyOn(daemon, "refreshDecisions").mockRejectedValue(new Error("Offline"));
  vi.spyOn(daemon, "refreshTasks").mockRejectedValue(new Error("Offline"));
  ui.closeView();
  ui.setRightTab("lawh");
  render(RightPane);
  expect(screen.getByTestId("decision-cached")).toBeVisible();
  await fireEvent.click(screen.getByRole("button", { name: "All decisions in Reading Room" }));
  expect(ui.view).toBe("inbox");
});
