import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { catalogFromAccounts, groupedRows, normalizeOptions, pickerRows, searchRows } from "../../chat/model-picker";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { usage } from "../../stores/usage.svelte";
import { normalizeQuotaSnapshot } from "../../usage/limits";
import Composer from "../canvas/Composer.svelte";
import ComposerModelPicker from "../canvas/ComposerModelPicker.svelte";

/** Mirrors what the daemon advertises per Claude model (crates/tamma-providers/src/drivers/claude.rs). */
const effort = (levels: string[], isDefault: string) => ({
  id: "reasoning_effort", label: "Reasoning effort", type: "select",
  choices: levels.map((id) => ({ id, label: id[0]!.toUpperCase() + id.slice(1), is_default: id === isDefault })),
});
const FAST = { id: "fast_mode", label: "Fast mode", type: "boolean", choices: [] };
/** `status` is what `provider.account.list` reports on an account (standby, exhausted, …). */
interface AccountRow {
  instance_id: string;
  driver: string;
  provider: string;
  display_name: string;
  account: string;
  billing: string;
  enabled: boolean;
  state: string;
  models: string[];
  status?: string;
  model_options?: Record<string, unknown>;
}
const ACCOUNTS: { accounts: AccountRow[] } = {
  accounts: [
    {
      instance_id: "claude-1", driver: "claudeAgent", provider: "claude", display_name: "Claude Code", account: "work",
      billing: "subscription", enabled: true, state: "active", models: ["sonnet", "opus", "haiku"],
      model_options: {
        // Sonnet 5.5 reasons at high by default and has no Fast mode; Opus 5.5 has it.
        sonnet: [effort(["low", "medium", "high", "xhigh", "max"], "high")],
        opus: [effort(["low", "medium", "high", "xhigh", "max"], "medium"), FAST],
        haiku: [effort(["low", "medium", "high", "xhigh", "max"], "medium")],
      },
    },
    { instance_id: "codex-1", driver: "codex", provider: "codex", display_name: "Codex", account: "personal", billing: "api", enabled: true, state: "active", models: ["gpt-5", "gpt-4.1"] },
    { instance_id: "old-1", driver: "codex", provider: "codex", display_name: "Codex", account: "", billing: "api", enabled: false, state: "active", models: ["gpt-4"] },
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
/** Per-test answers for an op, tried before the shared ones. */
let answers: Partial<Record<DaemonOp["op"], (op: DaemonOp) => unknown>> = {};

function mockDaemon(): void {
  sent = [];
  answers = {};
  vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
    if (cmd !== "daemon_call") return [] as never;
    const op = (args as { op: DaemonOp }).op;
    sent.push(op);
    if (answers[op.op]) return answers[op.op]!(op) as never;
    switch (op.op) {
      case "provider_account_list": return ACCOUNTS as never;
      case "routing_order_get": return { chain: { id: "desktop-orchestrator", scope: { role: op.role }, entries: GLOBAL } } as never;
      case "brain_status": return { enabled: false } as never;
      case "orc_queue_enqueue": return { queue_id: "q-1", state: "waiting" } as never;
      case "orc_queue_list": return { items: [] } as never;
      default: return {} as never;
    }
  });
}

/** Opens the picker; its search box is the floating layer's first control. */
async function openPicker(): Promise<HTMLElement> {
  fireEvent.click(screen.getByTestId("composer-provider"));
  const picker = await screen.findByTestId("model-picker");
  await waitFor(() => expect(within(picker).getByTestId("model-picker-default")).toBeInTheDocument());
  return picker;
}
const searchBox = (picker: HTMLElement) => within(picker).getByPlaceholderText("Search models");
const modelButtons = (picker: HTMLElement) => within(picker).getAllByTestId("model-picker-model");
const chatSends = () => sent.filter((op) => op.op === "orc_queue_enqueue");
const pickers = (props: { projectId?: string | null; fallbackLabel?: string } = {}) =>
  render(ComposerModelPicker, { projectId: props.projectId ?? "shop", fallbackLabel: props.fallbackLabel ?? "Choose a provider", ...props });

/** Picks an entry of the options menu; the menu stays open for the next choice. */
async function chooseOption(testId: string): Promise<void> {
  const menu = await screen.findByTestId("model-options-menu");
  await userEvent.click(within(menu).getByTestId(testId));
  await waitFor(() => expect(within(menu).getByTestId(testId)).toHaveAttribute("aria-checked", "true"));
}

async function closeOptions(): Promise<void> {
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(screen.queryByTestId("model-options-menu")).toBeNull());
}

beforeEach(() => {
  localStorage.clear();
  resetStore();
  mockDaemon();
  ACCOUNTS.accounts[0]!.state = "active";
  delete ACCOUNTS.accounts[1]!.status;
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  resetStore();
  usage.snapshot = null;
});

describe("the read model over discovered accounts", () => {
  it("groups the discovered models by account and keeps each model's supported options", () => {
    const catalog = catalogFromAccounts(ACCOUNTS);
    expect(catalog.map((a) => [a.instance_id, a.label])).toEqual([["claude-1", "Claude Code (work)"], ["codex-1", "Codex (personal)"]]);
    expect(catalog[0]?.models.map((m) => m.id)).toEqual(["sonnet", "opus", "haiku", ""]);
    expect(catalog[1]?.models.map((m) => m.id)).toEqual(["gpt-5", "gpt-4.1"]);
    expect(catalog[0]?.models[0]?.options.map((o) => o.id)).toEqual(["reasoning_effort"]);
    expect(catalog[0]?.models[0]?.options[0]).toMatchObject({ type: "select", choices: [{ id: "low" }, { id: "medium" }, { id: "high", is_default: true }, { id: "xhigh" }, { id: "max" }] });
    expect(catalog[0]?.models[1]?.options.map((o) => o.id)).toEqual(["reasoning_effort", "fast_mode"]);
    expect(catalog[0]?.models[2]?.options.map((o) => o.id)).toEqual(["reasoning_effort"]);
    expect(catalog[0]?.models[3]?.options).toEqual([]);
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

  it("renders one group per account and flattens back to the row order", () => {
    // "o" hits `opus` first (it starts with the letter), then sonnet, haiku and the account
    // default through their account, and both Codex models through theirs.
    const rows = searchRows(pickerRows(catalogFromAccounts(ACCOUNTS)), "o");
    expect(rows.map((r) => r.label)).toEqual(["", "opus", "sonnet", "haiku", "", "gpt-5", "gpt-4.1"]);
    const groups = groupedRows(rows);
    expect(groups.map((g) => [g.account === null, g.offset])).toEqual([[true, 0], [false, 1], [false, 5]]);
    expect(groups.map((g) => g.account?.label)).toEqual([undefined, "Claude Code (work)", "Codex (personal)"]);
    expect(groups.flatMap((g) => g.rows)).toEqual(rows);
    expect(groups[1]?.rows.map((r) => r.label)).toEqual(["opus", "sonnet", "haiku", ""]);
    expect(groups[2]?.rows.map((r) => r.label)).toEqual(["gpt-5", "gpt-4.1"]);
  });
});

describe("the message box model picker", () => {
  it("shows the account and model, and lists the discovered models grouped by account", async () => {
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    pickers({ fallbackLabel: "quota label" });

    // The trigger names the project default's account and model, not the quota label.
    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · sonnet");
    expect(screen.getByTestId("composer-provider")).not.toHaveTextContent("quota label");
    const picker = await openPicker();
    expect(within(picker).getByRole("listbox", { hidden: true })).toHaveAttribute("aria-label", "Models by account");
    const defaultRow = within(picker).getByTestId("model-picker-default");
    expect(defaultRow).toHaveTextContent("Default for this project");
    expect(within(defaultRow).getByTestId("model-picker-default-detail")).toHaveTextContent("Claude Code (work) · sonnet");
    expect(defaultRow).toHaveAttribute("aria-selected", "true");
    // One labelled group per account, holding all of that account's models.
    const groups = within(picker).getAllByTestId("model-picker-group");
    expect(groups.map((g) => g.getAttribute("role") + ":" + g.getAttribute("aria-label"))).toEqual(["group:Claude Code (work)", "group:Codex (personal)"]);
    expect(within(groups[0]!).getAllByTestId("model-picker-model").map((b) => b.textContent?.replace(/\s+/g, " ").trim())).toEqual([
      "sonnet Claude Code (work)", "opus Claude Code (work)", "haiku Claude Code (work)", "Account default Claude Code (work)",
    ]);
    expect(within(groups[1]!).getAllByTestId("model-picker-model").map((b) => b.textContent?.replace(/\s+/g, " ").trim())).toEqual(["gpt-5 Codex (personal)", "gpt-4.1 Codex (personal)"]);
    expect(within(picker).queryByText("gpt-4")).toBeNull();
    expect(within(picker).getAllByRole("option", { hidden: true }).map((o) => o.getAttribute("aria-selected"))).toEqual(["true", "false", "false", "false", "false", "false", "false"]);
  });

  it("shows each account's limits and when work resumes if every account is out", async () => {
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    const soon = Date.now() + 3_600_000;
    usage.snapshot = normalizeQuotaSnapshot({ accounts: [
      { instance_id: "claude-1", limits: { state: "out", used_pct: 100, window: "5h", resets_at_ms: soon, source: "exact" } },
      { instance_id: "codex-1", limits: { state: "near", used_pct: 95, window: "weekly", resets_at_ms: soon + 86_400_000, source: "exact" } },
    ] });
    pickers();
    let picker = await openPicker();
    const groups = within(picker).getAllByTestId("model-picker-group");
    expect(within(groups[0]!).getByTestId("limit-text")).toHaveTextContent(/^Out until \w{3} \d{2}:\d{2}$/);
    expect(within(groups[0]!).getByTestId("limit-badge-out")).toBeInTheDocument();
    expect(within(groups[1]!).getByTestId("limit-badge-near")).toHaveTextContent("Nearly used up");
    expect(within(picker).queryByTestId("work-resumes")).toBeNull();

    // Every account out: work waits, and the picker says until when.
    usage.snapshot = normalizeQuotaSnapshot({ accounts: [
      { instance_id: "claude-1", limits: { state: "out", resets_at_ms: soon, source: "exact" } },
      { instance_id: "codex-1", limits: { state: "out", resets_at_ms: soon + 86_400_000, source: "exact" } },
    ] });
    await userEvent.keyboard("{Escape}");
    picker = await openPicker();
    expect(within(picker).getByTestId("work-resumes")).toHaveTextContent(/^Work resumes at \w{3} \d{2}:\d{2}$/);
  });

  it("searches the list as you type", async () => {
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    pickers();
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

  it("offers only the options the chosen model supports, as radio items", async () => {
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    pickers();
    // The project default (sonnet) has effort levels and no Fast mode.
    expect(screen.getByTestId("model-options")).toHaveTextContent("Model options");
    fireEvent.click(screen.getByTestId("model-options"));
    const menu = await screen.findByTestId("model-options-menu");
    expect(within(menu).getByText("Reasoning effort")).toBeInTheDocument();
    expect(within(menu).queryByText("Fast mode")).toBeNull();
    const radios = within(menu).getAllByRole("menuitemradio", { hidden: true });
    expect(radios).toHaveLength(6);
    expect(within(menu).getByTestId("model-option-reasoning_effort-default")).toHaveAttribute("aria-checked", "true");
    expect(within(menu).getByTestId("model-option-reasoning_effort-max")).toHaveAttribute("aria-checked", "false");
    // An option chosen while the project default is shown applies to that model for this conversation.
    await chooseOption("model-option-reasoning_effort-high");
    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · sonnet");
    expect(screen.getByTestId("model-options")).toHaveTextContent("High");
    await closeOptions();

    // A model of its own: opus offers effort levels and Fast mode with a Default, On and Off.
    const picker = await openPicker();
    fireEvent.click(modelButtons(picker)[1]!);
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · opus");
    expect(screen.getByTestId("model-options")).toHaveTextContent("Model options");
    fireEvent.click(screen.getByTestId("model-options"));
    const second = await screen.findByTestId("model-options-menu");
    expect(within(second).getByTestId("model-option-reasoning_effort-medium")).toHaveAttribute("aria-checked", "false");
    expect(within(second).getAllByTestId(/^model-option-reasoning_effort-/)).toHaveLength(6);
    expect(within(second).getByTestId("model-option-fast_mode-default")).toHaveAttribute("aria-checked", "true");
    await chooseOption("model-option-reasoning_effort-high");
    await chooseOption("model-option-fast_mode-on");
    expect(screen.getByTestId("model-options")).toHaveTextContent("High · Fast mode");
    await chooseOption("model-option-fast_mode-off");
    expect(screen.getByTestId("model-options")).toHaveTextContent("High");
    expect(within(screen.getByTestId("model-options-menu")).getByTestId("model-option-fast_mode-default")).toHaveAttribute("aria-checked", "false");
    await closeOptions();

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
    await chooseOption("model-option-fast_mode-on");
    await closeOptions();
    expect(screen.getByTestId("model-options")).toHaveTextContent("High · Fast mode");

    fireEvent.input(screen.getByRole("textbox", { name: "Message Tamma" }), { target: { value: "ship it" } });
    fireEvent.click(screen.getByRole("button", { name: /^Send$/ }));
    await waitFor(() => expect(chatSends()).toMatchObject([
      { project_id: "shop", text: "ship it", model: { instance_id: "claude-1", model: "opus" }, options: { reasoning_effort: "high", fast_mode: true } },
    ]));

    // Fast mode Off is an explicit false, so Claude Code's own Fast setting does not stay on.
    fireEvent.click(screen.getByTestId("model-options"));
    await chooseOption("model-option-fast_mode-off");
    await closeOptions();
    fireEvent.input(screen.getByRole("textbox", { name: "Message Tamma" }), { target: { value: "slower please" } });
    fireEvent.click(screen.getByRole("button", { name: /^Send$/ }));
    await waitFor(() => expect(chatSends()).toHaveLength(2));
    expect(chatSends()[1]).toMatchObject({ text: "slower please", options: { reasoning_effort: "high", fast_mode: false } });

    // "Default for this project" clears the pick: the next message names no model at all.
    fireEvent.click(within(await openPicker()).getByTestId("model-picker-default"));
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · sonnet");
    expect(screen.getByTestId("model-options")).toHaveTextContent("Model options");
    fireEvent.input(screen.getByRole("textbox", { name: "Message Tamma" }), { target: { value: "back to default" } });
    fireEvent.click(screen.getByRole("button", { name: /^Send$/ }));
    await waitFor(() => expect(chatSends()).toHaveLength(3));
    const back = chatSends()[2]!;
    expect(back).toMatchObject({ project_id: "shop", text: "back to default" });
    expect(back).not.toHaveProperty("model");
    expect(back).not.toHaveProperty("options");

    // Another conversation starts from the project default and sends without a model.
    daemon.selectProject("farm");
    await waitFor(() => expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · sonnet"));
    fireEvent.input(screen.getByRole("textbox", { name: "Message Tamma" }), { target: { value: "hello farm" } });
    fireEvent.click(screen.getByRole("button", { name: /^Send$/ }));
    await waitFor(() => expect(chatSends()).toHaveLength(4));
    const farmSend = chatSends()[3]!;
    expect(farmSend).toMatchObject({ project_id: "farm", text: "hello farm" });
    expect(farmSend).not.toHaveProperty("model");
    expect(farmSend).not.toHaveProperty("options");

    // A pick of its own in the first conversation survives looking at another one.
    daemon.selectProject("shop");
    await waitFor(() => expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · sonnet"));
    fireEvent.click(modelButtons(await openPicker())[2]!);
    await waitFor(() => expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · haiku"));
    daemon.selectProject("farm");
    await waitFor(() => expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · sonnet"));
    daemon.selectProject("shop");
    await waitFor(() => expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · haiku"));
    expect(ui.chatPickFor("farm")).toBeNull();
  });

  it("walks the list with the keyboard, keeps the highlighted row in view and closes on Escape", async () => {
    const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    pickers();
    const trigger = screen.getByTestId("composer-provider");
    const catalogReads = sent.filter((op) => op.op === "provider_account_list").length;
    const picker = await openPicker();
    // Opening refreshes the discovered accounts; wait for that refresh before counting scrolls.
    await waitFor(() => expect(sent.filter((op) => op.op === "provider_account_list").length).toBe(catalogReads + 1));
    const search = searchBox(picker);
    await waitFor(() => expect(document.activeElement).toBe(search));
    expect(search).toHaveAccessibleName("Search models");
    const options = within(picker).getAllByRole("option", { hidden: true });
    expect(options).toHaveLength(7);
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    expect(search).toHaveAttribute("aria-activedescendant", options[0]!.id);
    scroll.mockClear();

    await userEvent.keyboard("{ArrowDown}");
    expect(search).toHaveAttribute("aria-activedescendant", options[1]!.id);
    await userEvent.keyboard("{ArrowDown}{ArrowDown}");
    expect(search).toHaveAttribute("aria-activedescendant", options[3]!.id);
    await userEvent.keyboard("{End}");
    expect(search).toHaveAttribute("aria-activedescendant", options[6]!.id);
    await userEvent.keyboard("{ArrowUp}");
    expect(search).toHaveAttribute("aria-activedescendant", options[5]!.id);
    // Every highlight change scrolls its row into the list viewport.
    const scrolled = scroll.mock.instances.filter((el): el is HTMLElement => el instanceof HTMLElement);
    // Two ArrowDowns pass through index 2 on the way to 3.
    expect(scrolled.map((el) => el.id)).toEqual([options[1]!.id, options[2]!.id, options[3]!.id, options[6]!.id, options[5]!.id]);
    expect(scrolled.at(-1)?.id).toBe(options[5]!.id);
    expect(scroll).toHaveBeenLastCalledWith({ block: "nearest" });
    await userEvent.keyboard("{Enter}");
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(trigger).toHaveTextContent("Codex (personal) · gpt-5");
    expect(ui.chatPickFor("shop")).toEqual({ instance_id: "codex-1", model: "gpt-5" });

    // Escape keeps the pick; "Default for this project" clears it.
    const reopened = await openPicker();
    expect(within(reopened).getByTestId("model-picker-default")).toHaveAttribute("aria-selected", "false");
    await waitFor(() => expect(document.activeElement).toBe(searchBox(reopened)));
    await userEvent.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(ui.chatPickFor("shop")).toEqual({ instance_id: "codex-1", model: "gpt-5" });
    fireEvent.click(within(await openPicker()).getByTestId("model-picker-default"));
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(ui.chatPickFor("shop")).toBeNull();
    expect(trigger).toHaveTextContent("Claude Code (work) · sonnet");
  });

  it("names the first account the routing can actually use, not one that is signed out", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    daemon.state.activeProjectId = "shop";
    // The order lists Claude first, but that account needs a sign-in; the daemon's dry run says
    // Codex answers instead.
    ACCOUNTS.accounts[0]!.state = "auth_required";
    answers.routing_simulate = (op) => {
      expect(op).toMatchObject({ role: "orchestrator", project_id: "shop" });
      return { status: "selected", selected: { instance_id: "codex-1", model: "gpt-5" } };
    };
    await daemon.loadChatProvider();
    expect(daemon.chatModel).toEqual({ instance_id: "codex-1", model: "gpt-5" });
    render(Composer);
    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Codex (personal) · gpt-5");
    expect(screen.getByTestId("composer-provider")).not.toHaveTextContent("Claude");
  });

  it("skips a signed-out account on its own when the daemon has no dry run", async () => {
    daemon.state.activeProjectId = "shop";
    ACCOUNTS.accounts[0]!.state = "auth_required";
    answers.routing_simulate = () => {
      throw new Error("unknown method");
    };
    // An older daemon: the first entry with an account that can answer stands in.
    await daemon.loadChatProvider();
    expect(daemon.chatModel).toEqual({ instance_id: "codex-1", model: "gpt-5" });
    // Out of quota counts too; with nobody able to answer, the first account is still named.
    ACCOUNTS.accounts[1]!.status = "exhausted";
    await daemon.loadChatProvider();
    expect(daemon.chatModel).toEqual({ instance_id: "claude-1", model: "" });
    expect(daemon.chatProvider).toBe("Claude Code (work)");
  });

  it("agrees with the routing order, not the quota label, on the default account and model", async () => {
    daemon.state.projects = [project("shop", "Shop")];
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    // The quota names another account than the project's chat default.
    daemon.state.quota = { provider: "codex", account: "Codex", sessionPct: 12, weeklyPct: 5, level: "ok" };
    render(Composer);
    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code (work) · sonnet");
    expect(screen.getByTestId("composer-provider")).not.toHaveTextContent("Codex");
    // The options on offer are the default model's: Sonnet has no Fast mode.
    fireEvent.click(screen.getByTestId("model-options"));
    const menu = await screen.findByTestId("model-options-menu");
    expect(within(menu).queryByTestId("model-option-fast_mode-on")).toBeNull();
    expect(within(menu).getByTestId("model-option-reasoning_effort-high")).toHaveAttribute("aria-checked", "false");
    await closeOptions();
    // Until the order is known, the old label stands in rather than a guess.
    daemon.chatModel = null;
    daemon.modelCatalog = [];
    await waitFor(() => expect(screen.getByTestId("composer-provider")).toHaveTextContent("Codex"));
    expect(screen.queryByTestId("model-options")).toBeNull();
  });

  it("shows Claude weekly limits only for the selected Claude model, hides them for other providers, and links to Claude usage settings when selected Claude runs out", async () => {
    daemon.state.activeProjectId = "shop";
    await daemon.loadChatProvider();
    const soon = Date.now() + 7_200_000;
    usage.snapshot = normalizeQuotaSnapshot({
      accounts: [
        {
          instance_id: "claude-1",
          projection: { provider: "claude", account: "work" },
          limits: { state: "ok", used_pct: 40, window: "weekly", window_id: "weekly", resets_at_ms: soon, source: "exact" },
          windows: [
            { id: "weekly", kind: "weekly", label: "Weekly", used_percent: 40, resets_at_ms: soon },
            { id: "weekly:sonnet", kind: "weekly", label: "Sonnet weekly", used_percent: 25, resets_at_ms: soon, model_scope: "sonnet" },
            { id: "weekly:opus", kind: "weekly", label: "Opus weekly", used_percent: 82, resets_at_ms: null, model_scope: "opus" },
          ],
        },
        {
          instance_id: "codex-1",
          projection: { provider: "codex", account: "personal" },
          limits: { state: "ok", used_pct: 10, window: "weekly", window_id: "weekly", resets_at_ms: soon, source: "exact" },
        },
      ],
    });
    pickers();

    // Default selection is Claude Sonnet: shows ONLY Sonnet weekly (with reset time), not Opus.
    expect(screen.getByTestId("claude-selected-weekly")).toHaveTextContent("Sonnet weekly · 25% used · resets");
    expect(screen.getByTestId("claude-selected-weekly")).not.toHaveTextContent("Opus");

    // Pick Opus: shows ONLY Opus weekly (without reset time since CLI gave null).
    let picker = await openPicker();
    expect(within(picker).getAllByTestId("model-picker-claude-weekly")).toHaveLength(1);
    expect(within(picker).getByTestId("model-picker-claude-weekly")).toHaveTextContent("Sonnet weekly · 25% used");
    fireEvent.click(modelButtons(picker)[1]!); // opus
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(screen.getByTestId("claude-selected-weekly")).toHaveTextContent("Opus weekly · 82% used");
    expect(screen.getByTestId("claude-selected-weekly")).not.toHaveTextContent("resets");

    // Selected Claude runs out: shows out-of-usage with reset time + link to Claude usage settings.
    usage.snapshot = normalizeQuotaSnapshot({
      accounts: [
        {
          instance_id: "claude-1",
          projection: { provider: "claude", account: "work" },
          limits: { state: "out", used_pct: 100, window: "weekly", window_id: "weekly", resets_at_ms: soon, source: "exact" },
          windows: [
            { id: "weekly:opus", kind: "weekly", label: "Opus weekly", used_percent: 100, resets_at_ms: soon, model_scope: "opus" },
          ],
        },
        {
          instance_id: "codex-1",
          projection: { provider: "codex", account: "personal" },
          limits: { state: "ok", used_pct: 10, window: "weekly", window_id: "weekly", resets_at_ms: soon, source: "exact" },
        },
      ],
    });
    await waitFor(() => expect(screen.getByTestId("claude-selected-out")).toBeInTheDocument());
    expect(screen.getByTestId("claude-usage-link")).toHaveAttribute("href", "https://claude.ai/settings/usage");

    // Switch to Codex: NOTHING about Claude is shown, even though unused Claude is exhausted!
    picker = await openPicker();
    expect(within(picker).getByTestId("model-picker-claude-usage-link")).toHaveAttribute(
      "href",
      "https://claude.ai/settings/usage",
    );
    fireEvent.click(modelButtons(picker)[4]!); // codex-1 gpt-5
    await waitFor(() => expect(screen.queryByTestId("model-picker")).toBeNull());
    expect(screen.queryByTestId("claude-selected-weekly")).toBeNull();
    expect(screen.queryByTestId("claude-selected-out")).toBeNull();
    expect(screen.queryByTestId("claude-usage-link")).toBeNull();

    // Reopen the picker while Codex is selected: unused Claude group shows NO limits or warnings.
    picker = await openPicker();
    const reopenedGroups = within(picker).getAllByTestId("model-picker-group");
    expect(within(reopenedGroups[0]!).queryByTestId("model-picker-limits")).toBeNull();
    expect(within(reopenedGroups[0]!).queryByTestId("limit-badge-out")).toBeNull();
    expect(within(picker).queryByTestId("model-picker-claude-out")).toBeNull();
    expect(within(picker).queryByTestId("model-picker-claude-weekly")).toBeNull();
    expect(within(reopenedGroups[1]!).getByTestId("model-picker-limits")).toBeInTheDocument();
  });
});
