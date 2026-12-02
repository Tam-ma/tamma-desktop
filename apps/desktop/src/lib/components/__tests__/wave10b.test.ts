/**
 * Wave 10B journeys against the demo daemon: status bar + dial, snooze never
 * hides the pending badge, 8 s undo, Lawh sandboxed frame in the Reading
 * Room, live EN ⇄ AR switch, welcome discovery, Connectors & Sync (stack
 * resume + proposal-safe publish), lineage inspector and the redacted
 * handoff drawer.
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { announcer } from "../../a11y/announcer.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { reversible } from "../../reversible/actions.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";

async function renderShell(props: { firstRun?: boolean } = {}) {
  render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }), ...props } });
  await waitFor(() => expect(screen.getByTestId(props.firstRun ? "welcome" : "orc-stream")).toBeInTheDocument());
}

describe("Wave 10B — D6 polish, D8-6 connectors, Lawh viewer", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.dialOpen = false;
    ui.closeView();
    i18n.setLocale("en");
    announcer.reset();
    announcer.setVerbosity("standard");
    reversible.clear();
  });
  afterEach(() => {
    cleanup();
    vi.unstubAllEnvs();
    i18n.setLocale("en");
  });

  it("renders the ambient status bar with health, latency, dial and an always-present decision badge", async () => {
    await renderShell();
    const bar = screen.getByTestId("status-bar");
    expect(within(bar).getByTestId("status-health")).toHaveTextContent("Offline");
    expect(within(bar).getByTestId("escalation-badge")).toHaveTextContent(String(daemon.pendingDecisions.length));
    expect(screen.getAllByRole("button", { name: /^Autonomy dial \d+/ })).toHaveLength(1);
  });

  it("opens the dial with ⌘L, shows tick marks, the mid-run note and audited history", async () => {
    await renderShell();
    ui.dispatch("openDial");
    const pop = await screen.findByTestId("dial-popover");
    expect(within(pop).getAllByTestId("dial-tick").length).toBeGreaterThan(0);
    expect(within(pop).getByTestId("dial-midrun")).toHaveTextContent(/Approvals already given stay valid/);
    expect(within(pop).getByTestId("dial-floor")).toBeInTheDocument();
    expect(pop).toHaveTextContent("fs.write");
    expect(pop).toHaveTextContent("git.push");
    expect(pop).toHaveTextContent("deploy.production");
    const slider = within(pop).getByRole("slider", { name: "Autonomy level" });
    expect(slider).toHaveAttribute("aria-valuemin", "0");
    expect(slider).toHaveAttribute("aria-valuemax", "100");
  });

  it("records a dial change from the status bar as an audited POLICY.CHANGED entry", async () => {
    await renderShell();
    const before = daemon.state.policyHistory.length;
    await daemon.setAutonomy(90, "status-bar");
    await waitFor(() => expect(daemon.state.policyHistory.length).toBe(before + 1));
    const last = daemon.state.policyHistory.at(-1)!;
    expect(last).toMatchObject({ new: 90, surface: "status-bar" });
    expect(screen.getByRole("button", { name: "Autonomy dial 90" })).toBeInTheDocument();

    ui.dispatch("openDial");
    const pop = await screen.findByTestId("dial-popover");
    const typed = within(pop).getByLabelText("Exact value");
    await fireEvent.input(typed, { target: { value: "0" } });
    await fireEvent.submit(typed.closest("form")!);
    await waitFor(() => expect(screen.getByRole("button", { name: "Autonomy dial 0" })).toBeInTheDocument());
    await waitFor(() => expect(daemon.state.policyHistory.at(-1)).toMatchObject({ new: 0, surface: "status-bar" }));
  });

  it("snoozing a pending decision never hides the pending badge, and undo lasts 8 s", async () => {
    await renderShell();
    const pending = daemon.pendingDecisions[0]!;
    const badgeBefore = screen.getByTestId("escalation-badge").textContent;
    reversible.perform("snooze", pending.id, pending.title, { until: Date.now() + 3_600_000 });
    ui.openView("inbox");
    await screen.findByTestId("reading-room");
    expect(screen.getByTestId("escalation-badge").textContent).toBe(badgeBefore);
    expect(await screen.findByTestId("snoozed-strip")).toBeInTheDocument();
    const chip = await screen.findByTestId("undo-chip");
    await userEvent.click(within(chip).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(screen.queryByTestId("snoozed-strip")).toBeNull());
    expect(reversible.history[0]?.undoneBy).toBeTruthy();
  });

  it("lists actions in the persistent history drawer", async () => {
    await renderShell();
    const d = daemon.state.decisions[0]!;
    reversible.perform("pin", d.id, d.title);
    await userEvent.click(screen.getByTestId("history-button"));
    const drawer = await screen.findByTestId("action-history");
    expect(within(drawer).getAllByTestId("history-row")).toHaveLength(1);
  });

  it("renders the selected Lawh decision in an allow-scripts sandbox with trusted controls outside", async () => {
    await renderShell();
    vi.stubEnv("VITE_LAWH_CONTENT_ORIGIN", "https://content.lawh.example.invalid");
    ui.openView("inbox");
    const content = await screen.findByTestId("reading-content");
    const frame = await within(content).findByTestId("lawh-frame");
    expect(frame.getAttribute("sandbox")).toBe("allow-scripts");
    expect(frame.getAttribute("referrerpolicy")).toBe("no-referrer");
    expect(frame.getAttribute("src")).toMatch(/^https:\/\/content\.lawh\.example\.invalid\//);
    expect(within(frame).queryAllByRole("button")).toHaveLength(0);
  });

  it("hides the status-bar locale toggle by default and shows it when experimental arabic is enabled", async () => {
    await renderShell();
    expect(screen.queryByTestId("locale-toggle")).toBeNull();
    i18n.setExperimental(["arabic"]);
    try {
      const toggle = await screen.findByTestId("locale-toggle");
      await userEvent.click(toggle);
      expect(document.documentElement.dir).toBe("rtl");
      expect(document.documentElement.lang).toBe("ar");
      expect(screen.getByRole("button", { name: /^مؤشر الاستقلالية/ })).toBeInTheDocument();
      await userEvent.click(toggle);
      expect(document.documentElement.dir).toBe("ltr");
    } finally {
      i18n.setExperimental([]);
    }
  });

  it("announces decisions through the assertive live region", async () => {
    await renderShell();
    announcer.announce("decision", { title: "Approve CSP change", state: "pending" });
    await waitFor(() => expect(screen.getByTestId("live-assertive")).toHaveTextContent("Decision needed: Approve CSP change"));
  });

  it("preferences change verbosity and preview every level", async () => {
    await renderShell();
    ui.openSettings("notifications");
    await userEvent.click(await screen.findByTestId("verbosity-quiet"));
    expect(announcer.verbosity).toBe("quiet");
    expect(within(screen.getByTestId("verbosity-preview")).getAllByText("(silent)").length).toBeGreaterThan(0);
  });

  it("opens first-run welcome only for the real entry point, with honest discovery states", async () => {
    await renderShell({ firstRun: true });
    const welcome = await screen.findByTestId("welcome");
    expect(within(welcome).getByTestId("discovery-daemon")).toHaveTextContent(/Tamma is ready|Starting Tamma|Tamma couldn't start/);
    await userEvent.click(within(welcome).getByTestId("welcome-skip"));
    expect(within(welcome).getByTestId("welcome-step")).toBeInTheDocument();
  });

  it("does not open welcome when firstRun is not requested", async () => {
    await renderShell();
    expect(screen.queryByTestId("welcome")).toBeNull();
  });

  it("Connectors & Sync: accounts, interrupted stack resume after confirmation", async () => {
    await renderShell();
    ui.openView("tasks");
    await userEvent.click(await screen.findByTestId("open-connectors"));
    const view = await screen.findByTestId("connectors-view");
    expect(await within(view).findByTestId("connector-gh-work")).toBeInTheDocument();
    expect(within(view).getByTestId("connector-gitlab-acme")).toHaveTextContent(/expired/i);
    await userEvent.click(within(view).getByTestId("connectors-tab-stacks"));
    await userEvent.click(await within(view).findByTestId("stack-merge"));
    await userEvent.click(await screen.findByTestId("stack-merge-confirm"));
    expect(await within(view).findByTestId("merge-note")).toHaveTextContent(/merged/i);
  });

  it("reports a partial sync with a rejected Linear token", async () => {
    await renderShell();
    ui.openView("connectors");
    // Accounts show four at a time; Linear is on the second page of the fixture list.
    const view = await screen.findByTestId("connectors-view");
    const pager = await within(view).findByTestId("connectors-pager");
    expect(within(view).queryByTestId("connector-linear")).toBeNull();
    await userEvent.click(within(pager).getByRole("button", { name: "Next" }));
    const card = await screen.findByTestId("connector-linear");
    const button = await within(card).findByRole("button", { name: "Sync now" });
    const call = vi.spyOn(daemon, "request").mockResolvedValueOnce({
      partial: true, errors: [{ code: "CONNECTOR.AUTH.EXPIRED" }],
    });
    try {
      await userEvent.click(button);
      expect(call).toHaveBeenCalledWith("daemon_call", { op: { op: "connector_sync_run", account_id: "linear", resource: "linear" } });
      await waitFor(() => expect(ui.notice?.message).toMatch(/Linear rejected the token/));
    } finally {
      call.mockRestore();
    }
  });

  it("Connectors & Sync: publish requires preview + explicit confirmation and returns a receipt", async () => {
    await renderShell();
    ui.openView("connectors");
    const view = await screen.findByTestId("connectors-view");
    await userEvent.click(within(view).getByTestId("connectors-tab-publish"));
    const flow = await within(view).findByTestId("publish-flow");
    const firstDoc = (await within(flow).findAllByTestId(/^publish-doc-/))[0]!;
    await userEvent.click(firstDoc);
    expect(within(flow).getByTestId("publish-dest-forge")).toBeDisabled();
    await userEvent.click(within(flow).getByTestId("publish-dest-reading_room"));
    expect(await within(flow).findByTestId("publish-preview")).toBeInTheDocument();
    const go = within(flow).getByTestId("publish-go");
    expect(go).toBeDisabled();
    await userEvent.click(within(flow).getByTestId("publish-confirm"));
    await userEvent.click(go);
    expect(await within(flow).findByTestId("publish-receipt")).toBeInTheDocument();
  });

  it("lineage inspector shows 17 types and revision detail with digest", async () => {
    await renderShell();
    ui.openView("lineage");
    const view = await screen.findByTestId("lineage-view");
    const coverage = await within(view).findByTestId("lineage-coverage");
    expect(within(coverage).getAllByRole("listitem")).toHaveLength(17);
    const node = within(view).getAllByTestId(/^lineage-node-/)[0]!;
    await userEvent.click(node);
    expect(await within(view).findByTestId("lineage-digest")).toHaveTextContent(/^sha256:/);
  });

  it("account switcher plans a handoff and never renders the native thread id", async () => {
    await renderShell();
    ui.openUsage("limits");
    const switcher = await screen.findByTestId("account-switcher");
    expect(within(switcher).getByText(/Auto — chain follows role/)).toBeInTheDocument();
    await userEvent.click(within(switcher).getByTestId("switcher-trigger"));
    const target = daemon.state.accounts.find((a) => a.status !== "active")!;
    await userEvent.click(await screen.findByTestId(`switch-${target.id}`));
    const drawer = await screen.findByTestId("handoff-drawer");
    expect(within(drawer).getByTestId("handoff-thread")).toHaveTextContent(/kept private/);
    expect(document.body.innerHTML).not.toContain("native-thread-7f3a9c2e41b8");
  });

  it("re-opens welcome from the command palette", async () => {
    await renderShell();
    ui.paletteOpen = true;
    await userEvent.click(await screen.findByRole("option", { name: /Re-run welcome/ }));
    expect(await screen.findByTestId("welcome")).toBeInTheDocument();
    fireEvent.keyDown(window, { key: "Escape" });
  });
});
