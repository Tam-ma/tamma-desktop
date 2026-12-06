import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import ProjectsSection from "./ProjectsSection.svelte";

function registry() {
  Object.assign(daemon.state, initialDaemonState());
  let seq = 0;
  function record(type: string, payload: Record<string, unknown>) {
    seq++;
    applyStoredEvents(daemon.state, [{
      seq: String(seq), event_id: "record-" + seq, type, payload, tags: [], correlation_id: "",
      recorded_at: "2026-01-01T00:00:00Z", schema_version: 1,
    }], false, []);
  }
  record("PROJECT.REGISTRATION.RECORDED", { projectId: "one", name: "First", registered: true });
  record("PROJECT.REGISTRATION.RECORDED", { projectId: "two", name: "Second", registered: true });
  return record;
}
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("renames the selected registration and removes only that project from the list", async () => {
  const record = registry();
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "project_rename") record("PROJECT.REGISTRATION.RECORDED", { projectId: op.project_id, name: op.name });
    if (op.op === "project_remove") record("PROJECT.REGISTRATION.REMOVED", { projectId: op.project_id });
    return {};
  });
  render(ProjectsSection, { show: "projects" });
  await fireEvent.click(screen.getByTestId("project-rename-one"));
  const name = screen.getByRole("textbox", { name: "Project name" });
  expect(name).toHaveValue("First");
  await fireEvent.input(name, { target: { value: "   " } });
  expect(screen.getByTestId("project-rename-save-one")).toBeDisabled();
  await fireEvent.input(name, { target: { value: "Renamed" } });
  await fireEvent.click(screen.getByTestId("project-rename-save-one"));
  expect(await screen.findByText("Renamed")).toBeInTheDocument();
  expect(screen.getByTestId("projects-list")).toHaveTextContent("Second");
  await fireEvent.click(screen.getByTestId("project-remove-one"));
  expect(screen.queryByText("Renamed")).toBeNull();
  expect(screen.getByTestId("projects-list")).toHaveTextContent("Second");
});

it("keeps a refused name editable and restores the saved name on cancel", async () => {
  registry();
  vi.spyOn(daemon, "call").mockRejectedValue(new Error("Name is reserved"));
  render(ProjectsSection, { show: "projects" });
  await fireEvent.click(screen.getByTestId("project-rename-two"));
  const name = screen.getByRole("textbox", { name: "Project name" });
  await fireEvent.input(name, { target: { value: "Reserved" } });
  await fireEvent.click(screen.getByTestId("project-rename-save-two"));
  expect(await screen.findByText("Name is reserved")).toBeInTheDocument();
  expect(name).toHaveValue("Reserved");
  await fireEvent.click(screen.getByTestId("project-rename-cancel-two"));
  expect(screen.queryByRole("textbox", { name: "Project name" })).toBeNull();
  expect(screen.getByTestId("projects-list")).toHaveTextContent("Second");
});
