import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { catalogFromAccounts, normalizeOptions, pickerRows, searchRows } from "../../chat/model-picker";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import Composer from "../canvas/Composer.svelte";
import ComposerModelPicker from "../canvas/ComposerModelPicker.svelte";

const EFFORT = (levels: string[]) => [
  { id: "reasoning_effort", label: "Reasoning effort", type: "select", choices: levels.map((id) => ({ id, label: id[0]!.toUpperCase() + id.slice(1), is_default: id === "medium" })) },
  { id: "fast_mode", label: "Fast mode", type: "boolean", choices: [] },
];
const ACCOUNTS = {
  accounts: [
    {
      instance_id: "claude-1", driver: "claudeAgent", provider: "claude", display_name: "Claude Code", account: "work",
      billing: "subscription", enabled: true, state: "active", models: ["sonnet", "opus", "haiku"],
      model_options: { sonnet: EFFORT(["low", "medium", "high"]), opus: EFFORT(["low", "high"]) },
    },
    { instance_id: "codex-1", driver: "codex", provider: "codex", display_name: "Codex", account: "personal", billing: "api", enabled: true, state: "active", models: ["gpt-5", "gpt-4.1"] },
    { instance_id: "old-1", driver: "codex", provider: "codex", enabled: false, state: "active", models: ["gpt-4"] },
  ],
};
const GLOBAL = [{ instance_id: "claude-1", model: "sonnet" }, { instance_id: "codex-1", model: "gpt-5" }];
const project = (id: string, name: string) => ({
  id, name, registered: true, scratch: false, branch: null, pr: null, status: "idle" as const,
  currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false,
});

function resetStore(): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  daemon.chatProvider = null;
  daemon.chatModel = null;
  daemon.modelCatalog = [];
  ui.chatPicks = {};
}

let sent: DaemonOp[];

function mockDaemon(): void {
  sent = [];
  vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
    if (cmd !== "daemon_call") return [] as never;
    const op = (args as { op: DaemonOp }).op;
    sent.push(op);
    switch (op.op) {
      case "provider_account_list": return ACCOUNTS as never;
      case "routing_order_get": return { chain: { id: "desktop-orchestrator", scope: { role: op.role }, entries: GLOBAL } } as never;
      case "brain_status": return { enabled: false } as never;
      case "orc_chat": return { reply: "ok" } as never;
      default: return {} as never;
    }
  });
}

/** Picks an entry of the options menu and waits for the menu to go. */
async function chooseOption(testId: string): Promise<void> {
  const menu = await screen.findByTestId("model-options-menu");
  await userEvent.click(within(menu).getByTestId(testId));
  await waitFor(() => expect(screen.queryByTestId("model-options-menu")).toBeNull());
}

/** Opens the picker; its search box is the floating layer's first control. */
async function openPicker(): Promise<HTMLElement> {
  fireEvent.click(screen.getByTestId("composer-provider"));
  const picker = await screen.findByTestId("model-picker");
  return picker;
}
const searchBox = (picker: HTMLElement) => within(picker).getByPlaceholderText("Search models");
const modelButtons = (picker: HTMLElement) => within(picker).getAllByTestId("model-picker-model");
const chatSends = () => sent.filter((op) => op.op === "orc_chat");

beforeEach(() => {
  localStorage.clear();
  resetStore();
  mockDaemon();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  resetStore();
});

describe("the read model over discovered accounts", () => {
  it("groups the discovered models by account and keeps each model's supported options", () => {
    const catalog = catalogFromAccounts(ACCOUNTS);
    expect(catalog.map((a) => [a.instance_id, a.label])).toEqual([["claude-1", "Claude Code (work)"], ["codex-1", "Codex (personal)"]]);
    expect(catalog[0]?.models.map((m) => m.id)).toEqual(["sonnet", "opus", "haiku", ""]);
    expect(catalog[1]?.models.map((m) => m.id)).toEqual(["gpt-5", "gpt-4.1"]);
    expect(catalog[0]?.models[0]?.options.map((o) => o.id)).toEqual(["reasoning_effort", "fast_mode"]);
    expect(catalog[0]?.models[0]?.options[0]).toMatchObject({ type: "select", choices: [{ id: "low" }, { id: "medium", is_default: true }, { id: "high" }] });
    expect(catalog[0]?.models[1]?.options[0]).toMatchObject({ choices: [{ id: "low" }, { id: "high" }] });
    expect(catalog[0]?.models[2]?.options).toEqual([]);
    expect(catalog[1]?.models[0]?.options).toEqual([]);
    expect(normalizeOptions([{ id: "reasoning_effort", type: "select", choices: [] }, { id: "speed", type: "select", choices: [{ id: "fast" }] }])).toEqual([]);
  });

  it("searches the model, the account and the provider, best matches first", () => {
    const rows = pickerRows(catalogFromAccounts(ACCOUNTS));
    expect(rows.map((r) => r.key)).toEqual(["default", "claude-1\u0000sonnet", "claude-1\u0000opus", "claude-1\u0000haiku", "claude-1\u0000", "codex-1\u0000gpt-5", "codex-1\u0000gpt-4.1"]);
    expect(searchRows(rows, "opus").map((r) => r.label)).toEqual(["", "opus"]);
    expect(searchRows(rows, "GPT").map((r) => r.label)).toEqual(["", "gpt-5", "gpt-4.1"]);
    expect(searchRows(rows, "personal").map((r) => r.label)).toEqual(["", "gpt-5", "gpt-4.1"]);
    expect(searchRows(rows, "claude").map((r) => r.label)).toEqual(["", "sonnet", "opus", "haiku", ""]);
    expect(searchRows(rows, "codex gpt").map((r) => r.label)).toEqual(["", "gpt-5", "gpt-4.1"]);
    expect(searchRows(rows, "nothing-here").map((r) => r.account)).toEqual([null]);
  });
});

describe("the message box model picker", () => {
  it("shows the account and model, and lists the discovered models grouped by account", async () => {
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    expect(daemon.chatProvider).toBe("Claude Code (work)");
    render(ComposerModelPicker, { projectId: "shop", defaultLabel: daemon.chatProvider ?? "" });

    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work)");
    const picker = await openPicker();
    expect(within(picker).getByRole("listbox", { hidden: true })).toHaveAttribute("aria-label", "Models by account");
    const defaultRow = within(picker).getByTestId("model-picker-default");
    expect(defaultRow).toHaveTextContent("Default for this project");
    expect(defaultRow).toHaveAttribute("aria-selected", "true");
    const groups = within(picker).getAllByRole("group", { hidden: true });
    expect(groups.map((g) => g.getAttribute("aria-label"))).toEqual(["Claude Code (work)", "Claude Code (work)", "Claude Code (work)", "Claude Code (work)", "Codex (personal)", "Codex (personal)"]);
    expect(modelButtons(picker).map((b) => [b.querySelector("span span")?.textContent, b.querySelector("span span + span")?.textContent])).toEqual([
      ["sonnet", "Claude Code (work)"], ["opus", "Claude Code (work)"], ["haiku", "Claude Code (work)"], ["Account default", "Claude Code (work)"],
      ["gpt-5", "Codex (personal)"], ["gpt-4.1", "Codex (personal)"],
    ]);
    expect(within(picker).queryByText("gpt-4")).toBeNull();
    expect(within(picker).getAllByRole("option", { hidden: true }).map((o) => o.getAttribute("aria-selected"))).toEqual(["true", "false", "false", "false", "false", "false", "false"]);
  });

  it("searches the list as you type", async () => {
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    render(ComposerModelPicker, { projectId: "shop", defaultLabel: daemon.chatProvider ?? "" });
    const picker = await openPicker();
    const search = searchBox(picker);
    expect(search).toHaveAttribute("role", "combobox");
    await fireEvent.input(search, { target: { value: "codex gpt" } });
    expect(modelButtons(picker).map((b) => b.textContent?.replace(/\s+/g, " ").trim())).toEqual(["gpt-5 Codex (personal)", "gpt-4.1 Codex (personal)"]);
    expect(within(picker).queryByText("sonnet")).toBeNull();
    await fireEvent.input(search, { target: { value: "zzz" } });
    expect(within(picker).getByTestId("model-picker-empty")).toHaveTextContent("No model matches");
    expect(within(picker).queryAllByTestId("model-picker-model")).toHaveLength(0);
    expect(within(picker).getByTestId("model-picker-default")).toBeInTheDocument();
  });

  it("offers only the options the chosen model supports", async () => {
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    render(ComposerModelPicker, { projectId: "shop", defaultLabel: daemon.chatProvider ?? "" });
    // The project default (sonnet) supports effort and fast mode.
    fireEvent.click(screen.getByTestId("model-options"));
    const menu = await screen.findByTestId("model-options-menu");
    expect(within(menu).getByText("Reasoning effort")).toBeInTheDocument();
    expect(within(menu).getByText("Fast mode")).toBeInTheDocument();
    expect(within(menu).getAllByTestId(/^model-option-reasoning_effort-(default|low|medium|high)$/)).toHaveLength(4);
    // An option chosen while the project default is shown applies to that model for this conversation.
    await chooseOption("model-option-reasoning_effort-high");
    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · sonnet");
    expect(screen.getByTestId("model-options")).toHaveTextContent("High");

    // A model of its own: opus offers effort levels without "medium", and still fast mode.
    const picker = await openPicker();
    fireEvent.click(modelButtons(picker)[1]!);
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · opus");
    expect(screen.getByTestId("model-options")).toHaveTextContent("Model options");
    fireEvent.click(screen.getByTestId("model-options"));
    const second = await screen.findByTestId("model-options-menu");
    expect(within(second).queryByTestId("model-option-reasoning_effort-medium")).toBeNull();
    expect(within(second).getAllByTestId(/^model-option-reasoning_effort-/)).toHaveLength(3);
    expect(within(second).getByTestId("model-option-fast_mode-on")).toBeInTheDocument();
    await chooseOption("model-option-reasoning_effort-high");
    fireEvent.click(screen.getByTestId("model-options"));
    await chooseOption("model-option-fast_mode-on");
    expect(screen.getByTestId("model-options")).toHaveTextContent("High · Fast mode");

    // A model without options shows no options menu at all.
    const third = await openPicker();
    fireEvent.click(modelButtons(third).find((b) => b.textContent?.startsWith("gpt-5"))!);
    await waitFor(() => expect(screen.getByTestId("composer-provider")).toHaveTextContent("Codex (personal) · gpt-5"));
    expect(screen.queryByTestId("model-options")).toBeNull();
  });

  it("sends the pick and its options with the message and remembers them per conversation", async () => {
    daemon.state.projects = [project("shop", "Shop"), project("farm", "Farm")];
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    render(Composer);

    const picker = await openPicker();
    fireEvent.click(modelButtons(picker)[1]!);
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    fireEvent.click(screen.getByTestId("model-options"));
    await chooseOption("model-option-reasoning_effort-high");
    fireEvent.click(screen.getByTestId("model-options"));
    await chooseOption("model-option-fast_mode-on");
    expect(screen.getByTestId("model-options")).toHaveTextContent("High · Fast mode");

    fireEvent.input(screen.getByRole("textbox", { name: "Message Tamma" }), { target: { value: "ship it" } });
    fireEvent.click(screen.getByRole("button", { name: /^Send$/ }));
    await waitFor(() => expect(chatSends()).toMatchObject([
      { project_id: "shop", text: "ship it", model: { instance_id: "claude-1", model: "opus" }, options: { reasoning_effort: "high", fast_mode: true } },
    ]));

    // Another conversation starts from the project default and sends without a model.
    daemon.selectProject("farm");
    await waitFor(() => expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work)"));
    expect(screen.getByTestId("composer-provider")).not.toHaveTextContent("opus");
    expect(screen.getByTestId("model-options")).toHaveTextContent("Model options");
    fireEvent.input(screen.getByRole("textbox", { name: "Message Tamma" }), { target: { value: "hello farm" } });
    fireEvent.click(screen.getByRole("button", { name: /^Send$/ }));
    await waitFor(() => expect(chatSends()).toHaveLength(2));
    const farmSend = chatSends()[1]!;
    expect(farmSend).toMatchObject({ project_id: "farm", text: "hello farm" });
    expect(farmSend).not.toHaveProperty("model");
    expect(farmSend).not.toHaveProperty("options");

    // Back in the first conversation, the pick is still there.
    daemon.selectProject("shop");
    await waitFor(() => expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · opus"));
    expect(screen.getByTestId("model-options")).toHaveTextContent("High · Fast mode");
  });

  it("walks the list with the keyboard and closes on Escape", async () => {
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    render(ComposerModelPicker, { projectId: "shop", defaultLabel: daemon.chatProvider ?? "" });
    const trigger = screen.getByTestId("composer-provider");
    const picker = await openPicker();
    const search = searchBox(picker);
    await waitFor(() => expect(document.activeElement).toBe(search));
    expect(search).toHaveAccessibleName("Search models");
    const options = within(picker).getAllByRole("option", { hidden: true });
    expect(options).toHaveLength(7);
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    expect(search).toHaveAttribute("aria-activedescendant", options[0]!.id);

    await userEvent.keyboard("{ArrowDown}");
    expect(search).toHaveAttribute("aria-activedescendant", options[1]!.id);
    await userEvent.keyboard("{ArrowDown}{ArrowDown}");
    expect(search).toHaveAttribute("aria-activedescendant", options[3]!.id);
    await userEvent.keyboard("{ArrowUp}");
    expect(search).toHaveAttribute("aria-activedescendant", options[2]!.id);
    await userEvent.keyboard("{Enter}");
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(trigger).toHaveTextContent("Claude Code (work) · opus");
    expect(ui.chatPickFor("shop")).toEqual({ instance_id: "claude-1", model: "opus" });
    // A pick of its own leaves "Default for this project" unselected; Escape keeps it.
    const reopened = await openPicker();
    expect(within(reopened).getByTestId("model-picker-default")).toHaveAttribute("aria-selected", "false");
    await waitFor(() => expect(document.activeElement).toBe(searchBox(reopened)));
    await userEvent.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(ui.chatPickFor("shop")).toEqual({ instance_id: "claude-1", model: "opus" });

    // "Default for this project" clears the pick.
    fireEvent.click(within(await openPicker()).getByTestId("model-picker-default"));
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(ui.chatPickFor("shop")).toBeNull();
    expect(trigger).toHaveTextContent("Claude Code (work)");
  });
});
