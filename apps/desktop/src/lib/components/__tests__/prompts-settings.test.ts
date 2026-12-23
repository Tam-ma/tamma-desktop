/**
 * Settings → Automation → Prompts: every workflow step's role+action prompt with
 * where it comes from (built in, your edit, this project), edit and reset.
 * With no project picked they act on your edit; with one picked, on that
 * project's edit, which Tamma keeps in its own settings (never the repository).
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { searchSettings } from "../../settings/pages";
import { PromptListError, humanize, loadLibrary, parseDetail, parsePage, stageEntries } from "../../settings/prompts";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";

async function openPrompts() {
  render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }) } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
  ui.showSettings("agents", "prompts");
  const panel = await screen.findByTestId("settings-prompts");
  await waitFor(() => expect(within(panel).getAllByTestId("prompt-row").length).toBeGreaterThan(0));
  return panel;
}

const STEP_KEYS = [
  "product_owner/triage-intake",
  "architect/plan-system-design",
  "tester/write-tests",
  "developer/implement-feature",
  "developer/implement-fix",
  "senior_developer/code-review",
  "tech_writer/write-user-docs",
  "product_owner/review-acceptance",
];

/** Waits until every page of the list is in (it takes several replies) and returns the rows' keys. */
async function loadedKeys(panel: HTMLElement): Promise<(string | null)[]> {
  await waitFor(() => expect(within(panel).queryByText("Loading prompts…")).toBeNull());
  return (await within(panel).findAllByTestId("prompt-row")).map((r) => r.getAttribute("data-prompt"));
}

const row = (panel: HTMLElement, key: string) => {
  const found = within(panel)
    .getAllByTestId("prompt-row")
    .find((r) => r.getAttribute("data-prompt") === key);
  if (!found) throw new Error(`no row ${key}`);
  return found;
};

describe("Settings → Automation → Prompts", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.view = "orc";
  });
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("is a page under Automation that search finds", () => {
    expect(searchSettings("prompts")).toContainEqual({ section: "automation", page: "prompts", sectionLabel: "Automation", pageLabel: "Prompts" });
    expect(searchSettings("implement fix").map((h) => `${h.section}/${h.page}`)).toContain("automation/prompts");
  });

  it("lists each workflow step's prompt with its source, from every page", async () => {
    const call = vi.spyOn(daemon, "call");
    const panel = await openPrompts();
    await waitFor(() => expect(within(panel).getAllByTestId("prompt-row")).toHaveLength(8));
    expect(call.mock.calls.filter(([op]) => op.op === "config_prompts").length).toBeGreaterThan(1);
    expect(screen.getByTestId("settings-content")).toHaveAttribute("data-page", "prompts");
    const keys = within(panel)
      .getAllByTestId("prompt-row")
      .map((r) => r.getAttribute("data-prompt"));
    expect(keys).toEqual(STEP_KEYS);
    const review = row(panel, "senior_developer/code-review");
    expect(review).toHaveTextContent("Senior developer");
    expect(review).toHaveTextContent("Review changes");
    expect(within(review).getByTestId("prompt-source")).toHaveTextContent("Built-in");
    expect(within(review).queryByTestId("prompt-reset")).toBeNull();
    expect(panel).toHaveTextContent("Prompt library version 98.");
  });

  it("edits into your layer and resets back to the built-in prompt", async () => {
    const panel = await openPrompts();
    const call = vi.spyOn(daemon, "call");
    let r = row(panel, "developer/implement-fix");
    await fireEvent.click(within(r).getByTestId("prompt-edit"));
    const editor = (await within(r).findByTestId("prompt-editor")) as HTMLTextAreaElement;
    expect(editor.value).toContain("implementing a bug fix");
    await fireEvent.input(editor, { target: { value: "Fix the smallest thing for {{role}}." } });
    await fireEvent.click(within(r).getByTestId("prompt-save"));
    expect(call).toHaveBeenCalledWith({ op: "config_prompt_set", role: "developer", action: "implement-fix", body: "Fix the smallest thing for {{role}}." });
    await waitFor(() => expect(within(row(panel, "developer/implement-fix")).getByTestId("prompt-source")).toHaveTextContent("Your edit"));
    expect(row(panel, "developer/implement-fix")).toHaveAttribute("data-source", "user");
    expect(panel).toHaveTextContent("Saved your prompt for Developer · implement-fix.");

    r = row(panel, "developer/implement-fix");
    await fireEvent.click(within(r).getByTestId("prompt-reset"));
    expect(call).toHaveBeenCalledWith({ op: "config_prompt_reset", role: "developer", action: "implement-fix" });
    await waitFor(() => expect(row(panel, "developer/implement-fix")).toHaveAttribute("data-source", "builtin"));
    expect(within(row(panel, "developer/implement-fix")).queryByTestId("prompt-reset")).toBeNull();
  });

  it("with a project picked, edits and resets that project's edit kept by Tamma", async () => {
    const panel = await openPrompts();
    const project = daemon.activeProjects[0];
    if (!project) throw new Error("no demo project");
    project.repoPath = "/work/demo-repo";
    const select = within(panel).getByTestId("prompts-project") as HTMLSelectElement;
    await waitFor(() => expect([...select.options].map((o) => o.value)).toContain("/work/demo-repo"));
    await fireEvent.change(select, { target: { value: "/work/demo-repo" } });
    await waitFor(() => expect(within(panel).getByTestId("prompts-scope")).toHaveTextContent(`Edits and resets apply to ${project.name} only.`));
    // The scope line shows at once; the project's list follows once all its pages are in.
    expect(await loadedKeys(panel)).toEqual(STEP_KEYS);
    const call = vi.spyOn(daemon, "call");

    let r = row(panel, "tester/write-tests");
    await fireEvent.click(within(r).getByTestId("prompt-edit"));
    await fireEvent.input(await within(r).findByTestId("prompt-editor"), { target: { value: "Project tests for {{role}}." } });
    await fireEvent.click(within(r).getByTestId("prompt-save"));
    expect(call).toHaveBeenCalledWith({ op: "config_prompt_set", role: "tester", action: "write-tests", body: "Project tests for {{role}}.", repo_path: "/work/demo-repo", scope: "project" });
    await waitFor(() => expect(row(panel, "tester/write-tests")).toHaveAttribute("data-source", "project"));
    r = row(panel, "tester/write-tests");
    expect(within(r).getByTestId("prompt-source")).toHaveTextContent("This project");
    expect(r).toHaveTextContent("This project has its own edit, kept by Tamma (not in the repository).");
    expect(r).not.toHaveTextContent(".tamma");

    await fireEvent.click(within(r).getByTestId("prompt-reset"));
    expect(call).toHaveBeenCalledWith({ op: "config_prompt_reset", role: "tester", action: "write-tests", repo_path: "/work/demo-repo", scope: "project" });
    await waitFor(() => expect(row(panel, "tester/write-tests")).toHaveAttribute("data-source", "builtin"));
    expect(within(row(panel, "tester/write-tests")).queryByTestId("prompt-reset")).toBeNull();
  });

  it("drops an open draft when the picked project changes, so it never saves into the new scope", async () => {
    const panel = await openPrompts();
    const project = daemon.activeProjects[0];
    if (!project) throw new Error("no demo project");
    project.repoPath = "/work/demo-repo";
    const select = within(panel).getByTestId("prompts-project") as HTMLSelectElement;
    await waitFor(() => expect([...select.options].map((o) => o.value)).toContain("/work/demo-repo"));

    // Save once (your edit) so a status message is showing, then start another draft.
    let r = row(panel, "developer/implement-fix");
    await fireEvent.click(within(r).getByTestId("prompt-edit"));
    await fireEvent.input(await within(r).findByTestId("prompt-editor"), { target: { value: "Yours for {{role}}." } });
    await fireEvent.click(within(r).getByTestId("prompt-save"));
    await waitFor(() => expect(panel).toHaveTextContent("Saved your prompt for Developer · implement-fix."));
    r = row(panel, "tester/write-tests");
    await fireEvent.click(within(r).getByTestId("prompt-edit"));
    await fireEvent.input(await within(r).findByTestId("prompt-editor"), { target: { value: "Meant for you only, {{role}}." } });

    const call = vi.spyOn(daemon, "call");
    await fireEvent.change(select, { target: { value: "/work/demo-repo" } });
    await waitFor(() => expect(within(panel).queryByTestId("prompt-editor")).toBeNull());
    expect(within(panel).queryByTestId("prompt-save")).toBeNull();
    expect(panel).not.toHaveTextContent("Saved your prompt");

    // Opening the editor again starts from the prompt in the new scope, not the old draft.
    expect(await loadedKeys(panel)).toEqual(STEP_KEYS);
    r = row(panel, "tester/write-tests");
    await fireEvent.click(within(r).getByTestId("prompt-edit"));
    expect(((await within(r).findByTestId("prompt-editor")) as HTMLTextAreaElement).value).not.toContain("Meant for you only");
    expect(call.mock.calls.map(([op]) => op.op)).not.toContain("config_prompt_set");
  });

  it("shows a role's other prompts, including its system prompt", async () => {
    const panel = await openPrompts();
    await fireEvent.change(within(panel).getByTestId("prompts-view"), { target: { value: "developer" } });
    await waitFor(() => expect(row(panel, "developer/_system")).toBeInTheDocument());
  });
});

describe("prompt library helpers", () => {
  it("parses the daemon listing and marks project overrides", () => {
    const lib = parsePage({
      seq: 4,
      prompts: [
        { role: "tester", action: "write-tests", source: "project", digest: "d", size: 12, user_override: false, project_override: true, front_matter: { variables: [], maxTokens: 8192 }, stages: ["test"] },
        { role: "architect", action: "plan-system-design", source: "builtin", stages: ["plan"] },
        { role: "x", action: "y", source: "elsewhere" },
        { role: "architect", action: "plan-work", source: "builtin", fallback: "refused" },
        { role: "architect", action: "other", source: "builtin", fallback: "unknown" },
      ],
      next_after: "roles/tester/write-tests",
    });
    expect(lib.prompts).toHaveLength(4);
    expect(lib.nextAfter).toBe("roles/tester/write-tests");
    expect(lib.seq).toBe(4);
    expect(lib.prompts[2]).toMatchObject({ action: "plan-work", fallback: "refused" });
    expect(lib.prompts[3]?.fallback).toBeUndefined();
    expect(lib.prompts[0]?.fallback).toBeUndefined();
    expect(lib.prompts[0]).toMatchObject({ source: "project", projectOverride: true, userOverride: false, digest: "d", size: 12, frontMatter: { maxTokens: 8192 } });
    expect(lib.prompts[1]).toMatchObject({ projectOverride: false });
    expect(stageEntries(lib.prompts).map((p) => p.action)).toEqual(["plan-system-design", "write-tests"]);
    expect(humanize("senior_developer")).toBe("Senior developer");
    expect(humanize("_system")).toBe("System");
  });

  it("reads one prompt's text only from a reply that has it", () => {
    const entry = { role: "tester", action: "write-tests", source: "user", stages: ["test"] };
    expect(parseDetail({ ...entry, body: "Mine" })).toMatchObject({ body: "Mine", source: "user" });
    expect(parseDetail(entry)).toBeNull();
    expect(parseDetail({ ...entry, body: "  " })).toBeNull();
    expect(parseDetail(null)).toBeNull();
  });

  it("asks for every page in turn and refuses a cursor that does not move on", async () => {
    const entry = (action: string) => ({ role: "tester", action, source: "builtin", stages: [] });
    const pages: Record<string, unknown> = {
      "": { seq: 5, prompts: [entry("a")], next_after: "roles/tester/a" },
      "roles/tester/a": { seq: 5, prompts: [entry("b")], next_after: "roles/tester/b" },
      "roles/tester/b": { seq: 5, prompts: [entry("c")], next_after: null },
    };
    const asked: (string | undefined)[] = [];
    const lib = await loadLibrary(async (after) => { asked.push(after); return pages[after ?? ""]; });
    expect(asked).toEqual([undefined, "roles/tester/a", "roles/tester/b"]);
    expect(lib).toMatchObject({ seq: 5 });
    expect(lib.prompts.map((p) => p.action)).toEqual(["a", "b", "c"]);

    const stuck = loadLibrary(async () => ({ seq: 5, prompts: [entry("a")], next_after: "roles/tester/a" }));
    await expect(stuck).rejects.toBeInstanceOf(PromptListError);
    await expect(stuck).rejects.toMatchObject({ key: "prompts.listStuck" });
  });

  it("starts the list over when the store changes between pages, and gives up if it keeps changing", async () => {
    const entry = (action: string) => ({ role: "tester", action, source: "builtin", stages: [] });
    // The first read sees version 1 then 2; the second read sees version 2 throughout.
    const replies = [
      { seq: 1, prompts: [entry("old")], next_after: "roles/tester/old" },
      { seq: 2, prompts: [entry("x")], next_after: null },
      { seq: 2, prompts: [entry("a")], next_after: "roles/tester/a" },
      { seq: 2, prompts: [entry("b")], next_after: null },
    ];
    const lib = await loadLibrary(async () => replies.shift());
    expect(lib.seq).toBe(2);
    expect(lib.prompts.map((p) => p.action)).toEqual(["a", "b"]);
    expect(replies).toHaveLength(0);

    let version = 0;
    const changing = loadLibrary(async (after) => ({ seq: after ? ++version : version, prompts: [entry("a")], next_after: after ? null : "roles/tester/a" }));
    await expect(changing).rejects.toMatchObject({ key: "prompts.listChanging" });
  });
});
