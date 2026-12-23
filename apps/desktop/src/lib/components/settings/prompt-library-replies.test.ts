import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import PromptsPanel from "./PromptsPanel.svelte";

const prompt = {
  role: "release_engineer", action: "review-release", source: "builtin", body: "Original",
  stages: ["release"], front_matter: { version: 2 },
};

beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.state.projects = [{
    registered: true, id: "project", repoPath: "/work/example", name: "Example", scratch: false,
    branch: null, pr: null, status: "idle", currentTask: "", activeSubThreads: 0,
    pendingDecisions: 0, completed: false,
  }];
});

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe("prompt library replies", () => {
  it.each([new Error("Library offline"), "Library offline"])("renders a failed listing", async (error) => {
    vi.spyOn(daemon, "call").mockRejectedValue(error);
    render(PromptsPanel);
    expect(await screen.findByRole("alert")).toHaveTextContent("Library offline");
    expect(screen.queryByTestId("prompt-row")).toBeNull();
  });

  it("keeps an unsaved draft editable after a write error and discards it on cancel", async () => {
    vi.spyOn(daemon, "call").mockResolvedValueOnce({ prompts: [prompt] }).mockRejectedValue("Write refused");
    render(PromptsPanel);
    const row = await screen.findByTestId("prompt-row");
    expect(row).toHaveTextContent("Release engineer");
    expect(row).toHaveTextContent("release · Version 2");
    await fireEvent.click(screen.getByTestId("prompt-edit"));
    const editor = screen.getByRole("textbox");
    const save = screen.getByTestId("prompt-save");
    expect(save).toBeDisabled();
    await fireEvent.input(editor, { target: { value: " " } });
    expect(save).toBeDisabled();
    await fireEvent.input(editor, { target: { value: "Revised" } });
    await fireEvent.click(save);
    expect(await screen.findByRole("alert")).toHaveTextContent("Write refused");
    expect(editor).toHaveValue("Revised");
    expect(save).toBeEnabled();
    await fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await fireEvent.click(screen.getByTestId("prompt-edit"));
    expect(screen.getByRole("textbox")).toHaveValue("Original");
  });

  it("keeps the selected project's library when the previous listing arrives late", async () => {
    let finish!: (value: unknown) => void;
    const previous = new Promise(resolve => { finish = resolve; });
    vi.spyOn(daemon, "call").mockImplementation(async op =>
      op.op === "config_prompts" && op.repo_path ? { prompts: [{ ...prompt, action: "project-action" }] } : previous);
    render(PromptsPanel);
    await fireEvent.change(screen.getByTestId("prompts-project"), { target: { value: "/work/example" } });
    await screen.findByText("project-action");
    finish({ prompts: [prompt] });
    await previous;
    await tick();
    await tick();
    expect(screen.getByTestId("prompt-row")).toHaveAttribute("data-prompt", "release_engineer/project-action");
  });

  it("shows an action that runs on its role's general prompt, and why", async () => {
    const fallback = (action: string, reason: string) => ({
      role: "architect", action, source: "builtin", body: "General rules for every action.",
      builtin_body: "", stages: ["plan"], fallback: reason,
    });
    vi.spyOn(daemon, "call").mockResolvedValue({
      prompts: [fallback("plan-work", "refused"), fallback("review-design", "downloading"), prompt],
    });
    render(PromptsPanel);
    const notes = await screen.findAllByTestId("prompt-fallback");
    // A prompt still downloading is waited for, never replaced: no reason this app knows.
    expect(notes.map((n) => n.getAttribute("data-reason"))).toEqual(["refused"]);
    expect(notes[0]).toHaveTextContent("Using the general prompt for this role: this version of Tamma couldn't use");
    // A prompt that answers itself has no such note.
    const rows = screen.getAllByTestId("prompt-row");
    const own = rows.find((r) => r.getAttribute("data-prompt") === "release_engineer/review-release");
    expect(own?.querySelector("[data-testid=prompt-fallback]")).toBeNull();
  });

  it("retains the draft if a save returns no usable prompt", async () => {
    vi.spyOn(daemon, "call").mockResolvedValueOnce({ prompts: [prompt] }).mockResolvedValue(null);
    render(PromptsPanel);
    await fireEvent.click(await screen.findByTestId("prompt-edit"));
    await fireEvent.input(screen.getByRole("textbox"), { target: { value: "Revised" } });
    await fireEvent.click(screen.getByTestId("prompt-save"));
    expect(screen.queryByRole("textbox")).toHaveValue("Revised");
    expect(screen.queryByRole("status")).toBeNull();
  });
});
