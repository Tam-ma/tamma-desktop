import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import AddProjectPrompt from "./AddProjectPrompt.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("keeps the created folder's name and displays Git help if the daemon cannot inspect its work tree", async () => {
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  const made: string[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
    if (cmd === "projects_root_get") return { path: "/projects", isDefault: true };
    if (cmd === "project_new_preview" || cmd === "project_create") {
      if (!("name" in args)) throw new Error("Missing folder name");
      const path = "/projects/" + args.name;
      if (cmd === "project_create") made.push(path);
      return { path };
    }
    if (cmd === "daemon_call" && "op" in args && args.op.op === "project_add" && args.op.path === made[0]) {
      throw Object.assign(new Error("Git could not inspect the folder"), { code: "PROJECT.GIT_UNREADABLE" });
    }
    throw new Error("Unexpected command " + cmd);
  });
  render(AddProjectPrompt, { initial: "new" });
  const input = screen.getByTestId("add-project-new-name");
  await fireEvent.input(input, { target: { value: "notes" } });
  await fireEvent.click(screen.getByTestId("add-project-new-submit"));
  expect(await screen.findByTestId("add-project-new-error")).toHaveTextContent("/projects/notes");
  expect(screen.getByTestId("tool-install-help-git")).toBeVisible();
  expect(input).toHaveValue("notes");
  expect(made).toEqual(["/projects/notes"]);
  expect(daemon.activeProject).toBeNull();
});
