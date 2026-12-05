import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import ProjectsRootSetting from "./ProjectsRootSetting.svelte";

afterEach(cleanup);
const initial = { path: "/work/default", isDefault: true };
const chosen = { path: "/work/chosen", isDefault: false };

it("retains the current root on cancel and shows the accepted folder after picking", async () => {
  let selection: typeof chosen | null = null;
  vi.spyOn(daemon, "request").mockImplementation(async (cmd) => {
    if (cmd === "projects_root_get") return initial;
    if (cmd === "projects_root_pick") return selection;
    throw new Error("Unexpected command");
  });
  render(ProjectsRootSetting);
  await screen.findByText(initial.path);
  const pick = screen.getByTestId("projects-root-pick");
  await fireEvent.click(pick);
  expect(screen.getByTestId("projects-root-path")).toHaveTextContent(initial.path);
  selection = chosen;
  await fireEvent.click(pick);
  expect(screen.getByTestId("projects-root-path")).toHaveTextContent(chosen.path);
  expect(screen.queryByTestId("projects-root-default")).toBeNull();
  expect(screen.getByTestId("projects-root-reset")).toBeVisible();
});

// BUG: the opening read can replace a folder selected while that read was pending.
it.fails("preserves the chosen folder when the initial read finishes late", async () => {
  let release!: (value: typeof initial) => void;
  const opening = new Promise<typeof initial>((resolve) => { release = resolve; });
  vi.spyOn(daemon, "request").mockImplementation((cmd) => cmd === "projects_root_get" ? opening : Promise.resolve(chosen));
  render(ProjectsRootSetting);
  await fireEvent.click(screen.getByTestId("projects-root-pick"));
  await screen.findByText(chosen.path);
  release(initial);
  await opening;
  await tick();
  expect(screen.getByTestId("projects-root-path")).toHaveTextContent(chosen.path);
});
