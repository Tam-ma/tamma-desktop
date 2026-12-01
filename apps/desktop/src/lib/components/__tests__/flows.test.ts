// End-to-end UI flows over the demo transport: global views, Lawh voting,
// Open Externally, completion flags and the Autonomy Dial. Every assertion
// waits on the daemon's event (never an optimistic local write).
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";

async function renderShell(experimental?: string[]) {
  render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0, ...(experimental ? { experimental } : {}) }) } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
  // The store is an app singleton; start every flow on the same project.
  daemon.selectProject("tamma-desktop");
}
const nav = () => screen.getByTestId("left-nav");

describe("Global views & interactive panes", () => {
  beforeEach(() => {
    localStorage.clear();
    i18n.setExperimental([]);
    ui.load();
    ui.zen = false;
    ui.view = "orc";
    ui.focusDecision = null;
  });
  afterEach(() => {
    cleanup();
    i18n.setExperimental([]);
    vi.restoreAllMocks();
  });

  it("shows the first request and partial reply while delivery is pending", async () => {
    await renderShell();
    daemon.state.threads["tamma-desktop"] = [];
    let finish!: () => void;
    const request = daemon.request.bind(daemon);
    vi.spyOn(daemon, "request").mockImplementation((method, params) =>
      params && "op" in params && params.op.op === "brain_status"
        ? request(method, params)
        : new Promise(resolve => { finish = () => resolve({reply:"Working on it."}); }));
    const box = screen.getByRole("textbox", {name:"Message Tamma"});
    await fireEvent.input(box, {target:{value:"Fix pageCount"}});
    await fireEvent.click(screen.getByRole("button", {name:"Send"}));
    await waitFor(() => expect(box).toHaveValue(""));
    expect(await screen.findByText("Fix pageCount")).toBeVisible();
    daemon.chatStreams["tamma-desktop"] = {turn:"one",after:1,text:"Working"};
    expect(await screen.findByText("Working")).toBeVisible();
    daemon.chatStreams["tamma-desktop"] = {turn:"one",after:2,text:"Working on it."};
    expect(await screen.findByText("Working on it.")).toBeVisible();
    finish();
    daemon.chatStreams = {};
  });

  it("shows the project’s Git setup instructions and preserves the unsent draft", async () => {
    await renderShell();
    const fix = 'Set your name and email for git first: git config --global user.name "Your Name" and git config --global user.email you@example.com';
    vi.spyOn(daemon, "sendOrc").mockRejectedValue({code: "PROJECT.GIT_IDENTITY_MISSING", message: fix});
    const box = screen.getByRole("textbox", {name: "Message Tamma"});
    await fireEvent.input(box, {target: {value: "Fix pageCount"}});
    await fireEvent.click(screen.getByRole("button", {name: "Send"}));
    expect(await screen.findByText(fix)).toBeVisible();
    expect(box).toHaveValue("Fix pageCount");
  });

  it("shows a Git identity warning after adding a project in Settings", async () => {
    await renderShell();
    ui.openSettings();
    ui.setSettingsSection("git", "projects");
    const add = within(await screen.findByTestId("projects-settings")).getByRole("button", {name: "Add project…"});
    const warning = "Set your name and email for git first.";
    daemon.state.live = {state: "connected", daemon: null, reason: null};
    const call = daemon.call.bind(daemon);
    vi.spyOn(daemon, "call").mockImplementation(op => op.op === "project_add"
      ? Promise.resolve({git_identity_warning: warning}) : call(op));
    await waitFor(() => expect(add).toBeEnabled());
    await userEvent.click(add);
    expect(await screen.findByText(warning)).toBeVisible();
  });

  it("left-nav utility buttons open each global view in the center zone and toggle back to orc", async () => {
    await renderShell();
    const cases = [
      ["Settings", "Settings"],
      ["Usage", "Usage & Limits"],
      ["Tasks", "Tasks"],
      ["Reading", "Reading Room"],
    ] as const;
    for (const [button, title] of cases) {
      await userEvent.click(within(nav()).getByRole("button", { name: new RegExp(`^${button}`) }));
      const view = await screen.findByTestId("global-view");
      expect(within(view).getByRole("heading", { level: 1 })).toHaveTextContent(title);
      expect(within(nav()).getByRole("button", { name: new RegExp(`^${button}`) })).toHaveAttribute("aria-pressed", "true");
      // Shell stays intact around the view. Settings is a full page, so the
      // sub-agent panel (and its direct-message bar) steps aside there only.
      expect(screen.getByTestId("left-nav")).toBeInTheDocument();
      if (title === "Settings") {
        expect(screen.queryByTestId("subthread-dock")).toBeNull();
        expect(screen.queryByRole("textbox", { name: /^Message @/ })).toBeNull();
      } else {
        expect(screen.getByTestId("subthread-dock")).toBeInTheDocument();
      }
    }
    await userEvent.click(within(nav()).getByRole("button", { name: /^Reading/ }));
    await waitFor(() => expect(screen.queryByTestId("global-view")).toBeNull());
    expect(screen.getByTestId("orc-stream")).toBeInTheDocument();
  });

  it("Esc and 'Back to chat' leave a global view", async () => {
    await renderShell();
    await userEvent.click(screen.getByTestId("quota-pill"));
    // bits-ui floats the popover with visibility:hidden until jsdom "measures" it.
    await fireEvent.click((await screen.findByText(/Open Usage & Limits/)).closest("button")!);
    expect(await screen.findByTestId("providers-dashboard")).toBeInTheDocument();
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.queryByTestId("global-view")).toBeNull());
    await userEvent.click(within(nav()).getByRole("button", { name: /^Tasks/ }));
    await userEvent.click(await screen.findByRole("button", { name: /Back to chat/ }));
    await waitFor(() => expect(screen.queryByTestId("global-view")).toBeNull());
  });

  it("Config Studio: preset → apply, Power TOML errors, simulate routing failover", async () => {
    await renderShell();
    await userEvent.click(within(nav()).getByRole("button", { name: /^Settings/ }));
    await userEvent.click(screen.getByTestId("settings-nav-advanced"));
    expect(screen.getByTestId("settings-content")).toHaveAttribute("data-page", "presets");
    const studio = await screen.findByTestId("config-studio");
    expect(within(studio).getByTestId("config-status")).toHaveTextContent("All changes saved");

    await userEvent.click(within(studio).getByRole("radio", { name: /Full Auto/ }));
    expect(within(studio).getByTestId("config-status")).toHaveTextContent(/unapplied change/);
    await userEvent.click(within(studio).getByRole("button", { name: /^Apply$/ }));
    await waitFor(() => expect(within(studio).getByTestId("config-status")).toHaveTextContent("All changes saved"));
    // The daemon's committed autonomy follows the preset.
    await waitFor(() => expect(screen.getByRole("button", { name: /Autonomy dial 100/ })).toBeInTheDocument());
    expect(within(studio).getByRole("button", { name: /Undo/ })).toBeEnabled();

    // The configuration file page: a bad value surfaces a line-numbered issue and blocks Apply.
    await userEvent.click(screen.getByTestId("settings-page-advanced-file"));
    const toml = within(studio).getByRole("textbox", { name: "Config TOML" }) as HTMLTextAreaElement;
    expect(toml.value).toMatch(/autonomy = 100/);
    await fireEvent.input(toml, { target: { value: toml.value.replace("autonomy = 100", "autonomy = 101") } });
    await waitFor(() => expect(within(studio).getByTestId("toml-issues")).toHaveTextContent(/L\d+\s*autonomy must be/));
    expect(within(studio).getByRole("button", { name: /^Apply$/ })).toBeDisabled();
    await userEvent.click(within(studio).getByRole("button", { name: "Discard" }));

    // Providers → When one runs out shows the saved fallback order and what would be used next.
    await userEvent.click(screen.getByTestId("settings-nav-providers"));
    await userEvent.click(screen.getByTestId("settings-page-providers-fallback"));
    const sim = await within(studio).findByTestId("simulate-routing");
    // Nothing is ranked yet, so the page says work will ask instead of guessing an order.
    expect(await within(sim).findByText(/No order chosen yet/)).toBeInTheDocument();
    expect(within(sim).getAllByRole("listitem").length).toBeGreaterThan(0);
  });

  it("sends a configuration question through project chat and displays the reply", async () => {
    await renderShell();
    await userEvent.click(within(nav()).getByRole("button", { name: /^Settings/ }));
    await userEvent.click(screen.getByTestId("settings-nav-advanced"));
    await userEvent.click(screen.getByTestId("settings-page-advanced-assistant"));
    const studio = within(await screen.findByTestId("config-studio"));
    const chat = vi.spyOn(daemon, "request").mockResolvedValueOnce({reply:"Select a second provider in Settings."});
    await userEvent.type(studio.getByLabelText("Ask Tamma to configure"), "How do I add a fallback?");
    await userEvent.click(studio.getByRole("button", {name:"Ask Tamma to configure"}));
    expect(chat).toHaveBeenCalledWith("daemon_call", {op:{op:"orc_chat", project_id:"tamma-desktop", text:"Help me configure my desktop settings. How do I add a fallback?"}});
    expect(await studio.findByText("Select a second provider in Settings.")).toBeInTheDocument();
  });

  it("Limits tab keeps 3-tier meters, tiers and the failover trail with switch-back", async () => {
    await renderShell();
    await userEvent.click(screen.getByTestId("quota-pill"));
    // bits-ui floats the popover with visibility:hidden until jsdom "measures" it.
    await fireEvent.click((await screen.findByText(/Open Usage & Limits/)).closest("button")!);
    const dash = await screen.findByTestId("providers-dashboard");
    const claude = within(dash).getByTestId("account-claude-max");
    for (const label of ["Live", "Passive", "Plan cap"]) expect(within(claude).getAllByText(label).length).toBeGreaterThan(0);
    expect(within(dash).getByTestId("recovery-indicator")).toHaveTextContent(/Back on/);
    expect(within(dash).getByTestId("failover-trail").querySelectorAll("li").length).toBe(3);
    expect(within(dash).getByLabelText("Compatible model tiers")).toBeInTheDocument();
  });

  it("Settings hides the sub-agent panel and 'Back to chat' restores it as it was", async () => {
    await renderShell();
    await userEvent.click(screen.getByRole("tab", { name: /@kimi/ }));
    expect(screen.getByRole("textbox", { name: "Message @kimi" })).toBeInTheDocument();

    await userEvent.click(within(nav()).getByRole("button", { name: /^Settings/ }));
    await screen.findByTestId("settings-hub");
    expect(screen.queryByTestId("subthread-dock")).toBeNull();
    expect(screen.queryByTestId("dock-strip")).toBeNull();
    expect(screen.getByRole("button", { name: /Toggle sub-agent panel/ })).toBeDisabled();
    // The saved layout is untouched; only its display is suspended, and the
    // panel shortcut cannot change it behind the page.
    expect(ui.dockMode).toBe("open");
    ui.toggleDock();
    expect(ui.dockMode).toBe("open");

    await userEvent.click(screen.getByRole("button", { name: /Back to chat/ }));
    await waitFor(() => expect(screen.getByTestId("subthread-dock")).toBeInTheDocument());
    expect(screen.getByRole("tab", { name: /@kimi/ })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("textbox", { name: "Message @kimi" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Toggle sub-agent panel/ })).toBeEnabled();
  });

  it("a collapsed sub-agent strip is also hidden in Settings and comes back collapsed", async () => {
    await renderShell();
    ui.setDockMode("collapsed");
    await screen.findByTestId("dock-strip");
    ui.openSettings("general");
    await screen.findByTestId("settings-hub");
    expect(screen.queryByTestId("dock-strip")).toBeNull();
    ui.closeView();
    await waitFor(() => expect(screen.getByTestId("dock-strip")).toBeInTheDocument());
    expect(screen.queryByTestId("subthread-dock")).toBeNull();
    ui.setDockMode("open");
  });

  it("the Autonomy control explains itself in plain words", async () => {
    await renderShell();
    const dial = screen.getByRole("button", { name: /Autonomy dial 75/ });
    expect(dial).toHaveAttribute("title", expect.stringMatching(/Choose how much Tamma can do without asking/));
    await userEvent.click(dial);
    expect(await screen.findByTestId("dial-help")).toHaveTextContent(/Higher numbers let Tamma do more without asking/);
    ui.dialOpen = false;
  });

  it("Tasks: 'Work on this in chat' drops a divider into the project thread and returns to orc", async () => {
    await renderShell();
    await userEvent.click(within(nav()).getByRole("button", { name: /^Tasks/ }));
    const board = await screen.findByTestId("tasks-board");
    expect(within(board).getByTestId("column-in_progress")).toHaveTextContent("TAM-57");
    await userEvent.click(within(board).getByRole("button", { name: "Work on TAM-57 in chat" }));
    await waitFor(() => expect(screen.queryByTestId("global-view")).toBeNull());
    expect(daemon.state.activeProjectId).toBe("tamma-saas");
    await waitFor(() => expect(daemon.activeThread.some((i) => i.kind === "divider" && /TAM-57/.test(i.label))).toBe(true));
  });

  it("Lawh: vote, then lock via lawh_decision_answer — counts and lock render strictly from daemon state", async () => {
    await renderShell();
    ui.openRight("lawh");
    const pane = await screen.findByTestId("right-pane");
    const card = within(pane).getByTestId("decision-lawh-14");
    const submit = within(card).getByTestId("decision-submit");
    expect(submit).toBeDisabled();

    // Selecting a radio option is draft-only (no optimistic vote count).
    const nonceRadio = within(card).getByRole("radio", { name: /Nonce every inline style/ });
    await userEvent.click(nonceRadio);
    expect(nonceRadio).toHaveAttribute("aria-checked", "true");
    expect(daemon.state.decisions.find((d) => d.id === "lawh-14")?.myVote).toBeNull();

    // Submitting a non-quorum vote persists it via lawh_decision_answer without locking.
    await userEvent.click(within(card).getByRole("button", { name: /Submit vote/ }));
    await waitFor(() => expect(daemon.state.decisions.find((d) => d.id === "lawh-14")?.myVote).toBe("nonce"));
    expect(within(card).getByTestId("confirmed-vote")).toBeInTheDocument();
    expect(daemon.state.decisions.find((d) => d.id === "lawh-14")?.lockedOption).toBeNull();

    // Switching to the quorum-reaching option and clicking Lock settles the decision.
    await userEvent.click(within(card).getByRole("radio", { name: /Allow for style-src only/ }));
    await userEvent.click(within(card).getByRole("button", { name: /Lock decision/ }));
    await waitFor(() => expect(within(card).getByText("Locked")).toBeInTheDocument());
    expect(within(card).queryByTestId("decision-submit")).toBeNull();
    expect(daemon.state.decisions.find((d) => d.id === "lawh-14")?.lockedOption).toBe("allow-style");
  });

  it("Lawh: always-escalate decisions need an explicit acknowledgement before locking", async () => {
    await renderShell();
    await userEvent.click(within(nav()).getByRole("button", { name: /^Reading/ }));
    const room = await screen.findByTestId("reading-room");
    const card = within(room).getByTestId("decision-lawh-15");
    await userEvent.click(within(card).getByRole("radio", { name: /Add jitter/ }));
    await waitFor(() => expect(within(card).getByRole("radio", { name: /Add jitter/ })).toHaveAttribute("aria-checked", "true"));
    expect(within(card).getByRole("button", { name: /Lock decision/ })).toBeDisabled();
    await userEvent.click(within(card).getByRole("checkbox"));
    expect(within(card).getByRole("button", { name: /Lock decision/ })).toBeEnabled();
  });

  it("Open Externally ↗ routes each tab's target through the native broker", async () => {
    await renderShell(["browser"]);
    const spy = vi.spyOn(daemon, "request");
    ui.openRight("diff");
    const pane = await screen.findByTestId("right-pane");
    expect(within(pane).getByTestId("pr-card")).toHaveTextContent("PR #2");
    expect(within(pane).getByTestId("diff-viewer")).toBeInTheDocument();
    await userEvent.click(within(pane).getByRole("button", { name: /Open Externally ↗/ }));
    expect(spy).toHaveBeenCalledWith("open_external", { url: expect.stringMatching(/^https:\/\/github\.com\//) });
    // Demo sessions report the honest native-only error instead of pretending.
    expect(await within(pane).findByRole("alert")).toHaveTextContent(/native TammaDesktop shell/);

    await userEvent.click(within(pane).getByRole("tab", { name: "Browser" }));
    expect(within(pane).getByRole("button", { name: /Open Externally ↗/ })).toBeDisabled();
    const url = within(pane).getByRole("textbox", { name: "Preview URL" });
    await userEvent.type(url, "localhost:5173{Enter}");
    expect(within(pane).getByRole("button", { name: /Open Externally ↗/ })).toBeEnabled();
    expect(JSON.parse(localStorage.getItem("tamma.desktop.preview.v1") ?? "{}")).toMatchObject({ url: "http://localhost:5173" });
  });

  it("Auto-open switch persists", async () => {
    await renderShell();
    ui.openRight("lawh");
    const pane = await screen.findByTestId("right-pane");
    const sw = within(pane).getByRole("switch", { name: "Auto-open" });
    expect(sw).toHaveAttribute("aria-checked", "true");
    await userEvent.click(sw);
    expect(sw).toHaveAttribute("aria-checked", "false");
    expect(ui.autoOpen).toBe(false);
  });

  it("flags a project Completed and re-activates it", async () => {
    await renderShell();
    expect(within(nav()).getByText(/Completed \(1\)/)).toBeInTheDocument();
    await userEvent.click(within(nav()).getByRole("button", { name: "Mark TammaDesktop completed" }));
    await waitFor(() => expect(within(nav()).getByText(/Completed \(2\)/)).toBeInTheDocument());
    if (!ui.completedOpen) await userEvent.click(within(nav()).getByText(/Completed \(2\)/));
    await userEvent.click(await within(nav()).findByRole("button", { name: "Re-activate TammaDesktop" }));
    await waitFor(() => expect(within(nav()).getByText(/Completed \(1\)/)).toBeInTheDocument());
  });
});
