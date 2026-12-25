import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import PromptsPanel from "./PromptsPanel.svelte";

/** A list entry: `config.prompts` carries no prompt text. */
const prompt = {
  role: "release_engineer", action: "review-release", key: "roles/release_engineer/review-release", source: "builtin",
  digest: "d", size: 8, stages: ["release"], front_matter: { version: 2 },
};
/** The same prompt as `config.prompt` gives it, with its text. */
const detail = { ...prompt, body: "Original" };

/** Answers each op with `replies[op]`: a value, or a function of the op. */
function daemonReplies(replies: Partial<Record<DaemonOp["op"], unknown | ((op: DaemonOp) => unknown)>>) {
  return vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    const reply = replies[op.op];
    return typeof reply === "function" ? (reply as (op: DaemonOp) => unknown)(op) : reply;
  });
}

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

  it("lists every page and asks for one prompt's text only when its editor opens", async () => {
    const second = { ...prompt, action: "sign-release", key: "roles/release_engineer/sign-release" };
    const call = daemonReplies({
      config_prompts: (op: DaemonOp) =>
        op.op === "config_prompts" && op.after === prompt.key
          ? { prompts: [second], next_after: null }
          : { prompts: [prompt], next_after: prompt.key },
      config_prompt: detail,
    });
    render(PromptsPanel);
    expect((await screen.findAllByTestId("prompt-row")).map((r) => r.getAttribute("data-prompt"))).toEqual([
      "release_engineer/review-release", "release_engineer/sign-release",
    ]);
    expect(call.mock.calls.map(([op]) => op)).toEqual([
      { op: "config_prompts" },
      { op: "config_prompts", after: prompt.key },
    ]);
    await fireEvent.click(screen.getAllByTestId("prompt-edit")[0]!);
    expect(await screen.findByRole("textbox")).toHaveValue("Original");
    expect(call).toHaveBeenLastCalledWith({ op: "config_prompt", role: "release_engineer", action: "review-release" });
  });

  it("shows why a prompt's text did not come and opens no editor", async () => {
    daemonReplies({
      config_prompts: { prompts: [prompt] },
      config_prompt: () => { throw new Error("prompt `release_engineer/review-release` is too large to send"); },
    });
    render(PromptsPanel);
    await fireEvent.click(await screen.findByTestId("prompt-edit"));
    expect(await screen.findByRole("alert")).toHaveTextContent("too large to send");
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByTestId("prompt-opening")).toBeNull();
  });

  it("says a prompt is too large to open in the person's words, from the daemon's code", async () => {
    daemonReplies({
      config_prompts: { prompts: [prompt] },
      config_prompt: () => Promise.reject({ code: "PROMPT.TOO_LARGE", message: "prompt `release_engineer/review-release` is 1200000 bytes to send" }),
    });
    render(PromptsPanel);
    await fireEvent.click(await screen.findByTestId("prompt-edit"));
    expect(await screen.findByRole("alert")).toHaveTextContent("This prompt is too large to open here.");
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("does not open the editor on text that was read before a reset", async () => {
    let finish!: (value: unknown) => void;
    const late = new Promise((resolve) => { finish = resolve; });
    const edited = { ...prompt, source: "user", user_override: true };
    daemonReplies({
      config_prompts: { prompts: [edited] },
      config_prompt: () => late,
      config_prompt_reset: prompt,
    });
    render(PromptsPanel);
    await fireEvent.click(await screen.findByTestId("prompt-edit"));
    expect(screen.getByTestId("prompt-opening")).toBeInTheDocument();
    await fireEvent.click(screen.getByTestId("prompt-reset"));
    expect(await screen.findByRole("status")).toHaveTextContent("Release engineer · review-release");
    expect(screen.queryByTestId("prompt-opening")).toBeNull();
    finish({ ...detail, source: "user", user_override: true, body: "Your deleted edit" });
    await late;
    await tick();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.getByTestId("prompt-row")).toHaveAttribute("data-source", "builtin");
  });

  it("shows no rows when a later page fails, not the rows of the scope before", async () => {
    const second = { ...prompt, action: "sign-release", key: "roles/release_engineer/sign-release" };
    daemonReplies({
      config_prompts: (op: DaemonOp) => {
        if (op.op !== "config_prompts" || !op.repo_path) return { seq: 1, prompts: [prompt, second], next_after: null };
        if (!op.after) return { seq: 1, prompts: [{ ...prompt, action: "project-action" }], next_after: "roles/release_engineer/project-action" };
        return Promise.reject(new Error("Second page failed"));
      },
    });
    render(PromptsPanel);
    expect(await screen.findAllByTestId("prompt-row")).toHaveLength(2);
    await fireEvent.change(screen.getByTestId("prompts-project"), { target: { value: "/work/example" } });
    expect(await screen.findByRole("alert")).toHaveTextContent("Second page failed");
    expect(screen.queryByTestId("prompt-row")).toBeNull();
    expect(screen.queryByText(/Prompt library version/)).toBeNull();
  });

  it("opens no editor for a reply without the prompt's text", async () => {
    daemonReplies({ config_prompts: { prompts: [prompt] }, config_prompt: prompt });
    render(PromptsPanel);
    await fireEvent.click(await screen.findByTestId("prompt-edit"));
    expect(await screen.findByRole("alert")).toHaveTextContent("Could not open this prompt.");
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("drops a prompt's text that arrives after the picked project changed", async () => {
    let finish!: (value: unknown) => void;
    const late = new Promise((resolve) => { finish = resolve; });
    daemonReplies({ config_prompts: { prompts: [prompt] }, config_prompt: () => late });
    render(PromptsPanel);
    await fireEvent.click(await screen.findByTestId("prompt-edit"));
    expect(screen.getByTestId("prompt-opening")).toHaveTextContent("Opening the prompt…");
    await fireEvent.change(screen.getByTestId("prompts-project"), { target: { value: "/work/example" } });
    finish(detail);
    await late;
    await tick();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByTestId("prompt-opening")).toBeNull();
  });

  it("keeps an unsaved draft editable after a write error and discards it on cancel", async () => {
    daemonReplies({
      config_prompts: { prompts: [prompt] },
      config_prompt: detail,
      config_prompt_set: () => Promise.reject("Write refused"),
    });
    render(PromptsPanel);
    const row = await screen.findByTestId("prompt-row");
    expect(row).toHaveTextContent("Release engineer");
    expect(row).toHaveTextContent("release · Version 2");
    await fireEvent.click(screen.getByTestId("prompt-edit"));
    const editor = await screen.findByRole("textbox");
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
    expect(await screen.findByRole("textbox")).toHaveValue("Original");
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

  it("finishes the last scope picked when an earlier listing never answers and a later one answers late", async () => {
    let finishProject!: (value: unknown) => void;
    const projectReply = new Promise((resolve) => { finishProject = resolve; });
    let unscoped = 0;
    vi.spyOn(daemon, "call").mockImplementation(async (op) => {
      if (op.op !== "config_prompts") return null;
      if (op.repo_path) return projectReply;
      // The first listing never answers; the one after the switch back does.
      return unscoped++ === 0 ? new Promise(() => {}) : { prompts: [prompt] };
    });
    render(PromptsPanel);
    expect(await screen.findByText("Loading prompts…")).toBeInTheDocument();
    await fireEvent.change(screen.getByTestId("prompts-project"), { target: { value: "/work/example" } });
    await fireEvent.change(screen.getByTestId("prompts-project"), { target: { value: "" } });
    expect((await screen.findAllByTestId("prompt-row")).map((r) => r.getAttribute("data-prompt"))).toEqual(["release_engineer/review-release"]);
    finishProject({ prompts: [{ ...prompt, action: "project-action" }] });
    await projectReply;
    await tick();
    await tick();
    expect(screen.queryByText("Loading prompts…")).toBeNull();
    expect(screen.getAllByTestId("prompt-row").map((r) => r.getAttribute("data-prompt"))).toEqual(["release_engineer/review-release"]);
  });

  it("loads the list again on Retry after a listing timed out", async () => {
    let finish!: (value: unknown) => void;
    const retried = new Promise((resolve) => { finish = resolve; });
    let asked = 0;
    vi.spyOn(daemon, "call").mockImplementation(async (op) => {
      if (op.op !== "config_prompts") return null;
      if (asked++ === 0) throw { code: "DAEMON.TIMEOUT", message: "Tamma took too long to respond" };
      return retried;
    });
    render(PromptsPanel);
    expect(await screen.findByRole("alert")).toHaveTextContent("Tamma took too long to respond");
    expect(screen.queryByTestId("prompt-row")).toBeNull();
    const retry = screen.getByTestId("prompts-retry");
    expect(retry).toHaveTextContent("Try again");
    await fireEvent.click(retry);
    expect(screen.getByTestId("prompts-retry")).toBeDisabled();
    expect(screen.queryByRole("alert")).toBeNull();
    finish({ prompts: [prompt], next_after: null });
    expect((await screen.findAllByTestId("prompt-row")).map((r) => r.getAttribute("data-prompt"))).toEqual(["release_engineer/review-release"]);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByTestId("prompts-retry")).toBeNull();
    expect(asked).toBe(2);
  });

  it("shows an action that runs on its role's general prompt, and why", async () => {
    const fallback = (action: string, reason: string) => ({
      role: "architect", action, key: `roles/architect/${action}`, source: "builtin", digest: "d", size: 31,
      stages: ["plan"], fallback: reason,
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
    daemonReplies({ config_prompts: { prompts: [prompt] }, config_prompt: detail, config_prompt_set: null });
    render(PromptsPanel);
    await fireEvent.click(await screen.findByTestId("prompt-edit"));
    await fireEvent.input(await screen.findByRole("textbox"), { target: { value: "Revised" } });
    await fireEvent.click(screen.getByTestId("prompt-save"));
    expect(screen.queryByRole("textbox")).toHaveValue("Revised");
    expect(screen.queryByRole("status")).toBeNull();
  });
});
