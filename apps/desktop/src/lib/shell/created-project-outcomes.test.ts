import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import { cloneIntoProjects, createNewProject } from "./new-project.svelte";

const path = "/fixtures/projects/notes";
const url = "https://example.test/team/notes.git";
const missingGit = Object.assign(new Error("Git unavailable"), { code: "GIT.NOT_FOUND" });
beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  daemon.connection.phase = "connected";
  daemon.connection.platform = "linux";
});
afterEach(() => vi.restoreAllMocks());

it("keeps the project when git initialization needs an identity and returns the warning for the notice", async () => {
  vi.spyOn(daemon, "request").mockResolvedValue({ path });
  vi.spyOn(daemon, "call").mockResolvedValue({ project_id: "notes", path, git: false });
  vi.spyOn(daemon, "makeProjectGitRepo").mockResolvedValue("Set a commit identity");
  expect(await createNewProject("notes", undefined, { git: true })).toEqual({
    kind: "added", notice: { level: "info", message: "Set a commit identity" },
  });
  expect(daemon.activeProject).toMatchObject({ id: "notes", registered: true, repoPath: path });
});

it.each([true, false])("opens Git installation help on demand when initialization fails (browser available: %s)", async available => {
  const opened: string[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (command, args) => {
    if (command === "project_create") return { path };
    if (command === "open_external" && "url" in args) {
      opened.push(String(args.url));
      if (!available) throw new Error("Browser unavailable");
      return null;
    }
    return {};
  });
  vi.spyOn(daemon, "call").mockResolvedValue({ project_id: "notes", path });
  vi.spyOn(daemon, "makeProjectGitRepo").mockRejectedValue(missingGit);
  const result = await createNewProject("notes", undefined, { git: true });
  expect(result).toMatchObject({ kind: "added", notice: { level: "error", missingTool: "git" } });
  expect(daemon.activeProject?.id).toBe("notes");
  expect(opened).toEqual([]);
  if (result.kind === "added") result.notice?.action?.run();
  expect(opened).toEqual(["https://git-scm.com/downloads/linux"]);
});

it("keeps registration warnings from a cloned project", async () => {
  vi.spyOn(daemon, "request").mockResolvedValue({ path });
  vi.spyOn(daemon, "call").mockResolvedValue({ project_id: "notes", git_identity_warning: "Check the commit identity" });
  expect(await cloneIntoProjects(url, "request")).toEqual({ kind: "added", notice: { level: "info", message: "Check the commit identity" } });
  expect(daemon.activeProject?.id).toBe("notes");
});

it.each([null, missingGit])("explains why a cloned folder could not be registered", async refusal => {
  vi.spyOn(daemon, "request").mockResolvedValue({ path });
  const rpc = vi.spyOn(daemon, "call");
  if (refusal) rpc.mockRejectedValue(refusal);
  else rpc.mockResolvedValue(null);
  const result = await cloneIntoProjects(url, "request");
  expect(result).toMatchObject({ kind: "error", message: expect.stringContaining(path) });
  expect("missingTool" in result ? result.missingTool : null).toBe(refusal ? "git" : null);
  expect(daemon.state.projects.some(p => p.id === "notes")).toBe(false);
});

it.each([new Error("Clone interrupted"), "Volume unavailable"])("keeps an unrecognized clone refusal visible", async failure => {
  vi.spyOn(daemon, "request").mockRejectedValue(failure);
  expect(await cloneIntoProjects(url, "request")).toEqual({ kind: "error", message: String(failure instanceof Error ? failure.message : failure) });
});
