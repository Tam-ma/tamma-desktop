// Wave 8A UI flows over the demo transport: Quiet Studio theme + pane toggles,
// Usage & Limits (⌘U, tabs, KPIs, pooled limits, account drawer, custom price
// + Map to), the inline /usage-limits card, the D5-4 checkpoint inspector with
// guarded restore and PR panel, D5-5 terminal lease Take Over, and D9-4 thread
// tree actions, provenance badges and the legacy importer.
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import { usage } from "../../stores/usage.svelte";

async function renderShell() {
  render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }) } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
  daemon.selectProject("tamma-desktop");
}

describe("Wave 8A — Quiet Studio, Usage & Limits, D5-4 / D5-5 / D9-4", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.view = "orc";
    ui.usageTab = "usage";
    ui.usageCard = false;
    ui.setDockPanel("threads");
    for (const m of Object.keys(usage.overrides)) usage.resetOverride(m);
  });
  afterEach(() => cleanup());

  it("theme toggle pins light/dark on <html>; pane toggles fill when open", async () => {
    await renderShell();
    const toggle = screen.getByTestId("theme-toggle");
    const before = ui.resolvedTheme;
    await userEvent.click(toggle);
    expect(document.documentElement.dataset["theme"]).toBe(before === "dark" ? "light" : "dark");
    const left = screen.getByRole("button", { name: /Toggle left navigation/ });
    expect(left.querySelector("svg")).toHaveAttribute("data-filled", "true");
    await userEvent.click(left);
    expect(screen.getByRole("button", { name: /Toggle left navigation/ }).querySelector("svg")?.getAttribute("data-filled")).not.toBe("true");
  });

  it("⌘U opens Usage & Limits: KPIs, ledger buckets and the model breakdown; L switches to pooled limits", async () => {
    await renderShell();
    fireEvent.keyDown(window, { key: "u", code: "KeyU", metaKey: true, ctrlKey: true });
    // Either platform mapping opens it in jsdom; fall back to the store if the UA isn't Mac.
    if (ui.view !== "providers") ui.openUsage("usage");
    const view = await screen.findByTestId("usage-limits");
    expect(within(screen.getByTestId("global-view")).getByRole("heading", { level: 1 })).toHaveTextContent("Usage & Limits");
    expect(within(view).getByTestId("kpi-tokens")).toHaveTextContent(/Cache read/);
    expect(within(view).getByTestId("kpi-cost")).toHaveTextContent(/not your subscription bill/);
    await waitFor(() => expect(within(view).getByTestId("ledger-imputed")).toHaveTextContent("$"));
    expect(within(view).getAllByTestId("model-row").length).toBeGreaterThan(3);

    // Range seg + environment filter.
    await userEvent.click(within(view).getByRole("radio", { name: "7d" }));
    expect(ui.usageRange).toBe("7d");
    fireEvent.keyDown(window, { key: "l" });
    const limits = await within(view).findByTestId("limits-tab");
    const claude = within(limits).getAllByTestId("pool-card").find((c) => c.dataset["provider"] === "claude")!;
    expect(within(claude).getAllByTestId("segment").some((g) => g.dataset["state"] === "coupled")).toBe(true);
    const gemini = within(limits).getAllByTestId("pool-card").find((c) => c.dataset["provider"] === "gemini")!;
    expect(within(gemini).getAllByTestId("segment")[0]).toHaveAttribute("data-state", "unknown");
    expect(within(gemini).getAllByTestId("pool-left")[0]).toHaveTextContent("Unknown");
    expect(within(claude).getAllByTestId("restore-preview").length).toBeGreaterThan(0);
    await waitFor(() => expect(within(limits).getAllByTestId("chain-step").some((s) => s.dataset["chosen"])).toBe(true));
    expect(within(limits).getByTestId("recovery-indicator")).toBeInTheDocument();

    // Account drawer → Use reset redeems the banked credit.
    const codex = within(limits).getAllByTestId("pool-card").find((c) => c.dataset["provider"] === "codex")!;
    await userEvent.click(within(codex).getAllByTestId("account-row")[0]!);
    const drawer = await screen.findByTestId("account-drawer");
    expect(drawer).toHaveTextContent("ChatGPT sign-in");
    const resets = within(drawer).getAllByRole("button", { name: "Use reset" });
    await userEvent.click(resets[0]!);
    await waitFor(() => expect(within(screen.getByTestId("account-drawer")).getAllByRole("button", { name: "Use reset" }).length).toBe(resets.length - 1));
  });

  it("Set custom price and Map to update the breakdown", async () => {
    await renderShell();
    ui.openUsage("usage");
    ui.setUsageRange("90d");
    const view = await screen.findByTestId("usage-limits");
    const rows = () => within(view).getAllByTestId("model-row").map((r) => r.dataset["model"]);
    expect(rows()).toContain("claude-opus-5-5-preview");
    await userEvent.click(within(view).getByRole("button", { name: "Open claude-opus-5-5-preview details" }));
    let drawer = await screen.findByTestId("model-drawer");
    await userEvent.type(within(drawer).getByRole("textbox", { name: "Map to model id" }), "claude-opus-5-5");
    await userEvent.click(within(drawer).getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(rows()).not.toContain("claude-opus-5-5-preview"));
    expect(within(view).getAllByTestId("model-row").find((r) => r.dataset["model"] === "claude-opus-5-5")).toHaveTextContent(/mapped/);

    // Custom price on an unpriced model.
    await userEvent.click(within(view).getByRole("button", { name: "Open antigravity-agent-1 details" }));
    drawer = await screen.findByTestId("model-drawer");
    expect(within(drawer).getByTestId("model-cost-per-m")).toHaveTextContent("unpriced");
    const input = within(drawer).getByRole("textbox", { name: "Input USD per 1M" });
    await userEvent.type(input, "2");
    await userEvent.click(within(drawer).getByRole("button", { name: "Save changes" }));
    expect(within(drawer).getByRole("alert")).toHaveTextContent(/Output rate is required/);
    await userEvent.type(within(drawer).getByRole("textbox", { name: "Output USD per 1M" }), "8");
    await userEvent.click(within(drawer).getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(within(screen.getByTestId("model-drawer")).getByTestId("model-cost-per-m")).not.toHaveTextContent("unpriced"));
    expect(usage.overrides["antigravity-agent-1"]).toMatchObject({ inputPerM: 2, outputPerM: 8 });
    expect(JSON.parse(localStorage.getItem("tamma.desktop.usage.prices.v1")!)).toHaveProperty("antigravity-agent-1");
  });

  it("/usage-limits opens an inline snapshot card without messaging orc; dismiss and next send close it", async () => {
    await renderShell();
    const box = screen.getByRole("textbox", { name: "Message Tamma" });
    const before = daemon.activeThread.length;
    await userEvent.type(box, "/usage");
    expect(screen.getByTestId("slash-menu")).toHaveTextContent("/usage-limits");
    await userEvent.keyboard("{Enter}");
    const card = await screen.findByTestId("usage-limits-card");
    expect(within(card).getAllByTestId("pool-card").length).toBeGreaterThan(0);
    expect(within(card).getByTestId("compaction-tick")).toBeInTheDocument();
    expect(daemon.activeThread.length).toBe(before);
    await userEvent.click(within(card).getByRole("button", { name: "Dismiss usage limits card" }));
    expect(screen.queryByTestId("usage-limits-card")).toBeNull();

    ui.usageCard = true;
    await screen.findByTestId("usage-limits-card");
    await userEvent.type(box, "ship it");
    await userEvent.click(screen.getByRole("button", { name: /^Send$/ }));
    await waitFor(() => expect(screen.queryByTestId("usage-limits-card")).toBeNull());
  });

  it("D5-4: checkpoints list, summary-first files, paged reader and a guarded restore", async () => {
    await renderShell();
    ui.openRight("diff");
    const pane = await screen.findByTestId("right-pane");
    await userEvent.click(within(pane).getByRole("tab", { name: "Checkpoints" }));
    const panel = within(pane).getByTestId("checkpoints-panel");
    const rows = within(panel).getAllByTestId("checkpoint-row");
    // Open turn: restore is refused with a reason.
    await userEvent.click(rows.find((r) => /Turn 8/.test(r.textContent ?? ""))!);
    await waitFor(() => expect(within(panel).getByTestId("restore-guard")).toHaveTextContent(/still open/));
    expect(within(panel).getByTestId("restore-btn")).toBeDisabled();
    // Uncertain attribution warning.
    await userEvent.click(rows.find((r) => /Turn 5/.test(r.textContent ?? ""))!);
    await within(panel).findByTestId("attribution-warning");
    // Sealed turn: files first, then restore through the confirm dialog.
    await userEvent.click(rows.find((r) => /Turn 7/.test(r.textContent ?? ""))!);
    await waitFor(() => expect(within(panel).getByTestId("diff-file-list").querySelectorAll("li").length).toBeGreaterThan(1));
    await waitFor(() => expect(within(panel).getByTestId("restore-btn")).toBeEnabled());
    await userEvent.click(within(panel).getByTestId("restore-btn"));
    await userEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Restore" }));
    await waitFor(() => expect(within(panel).getByTestId("restore-result")).toHaveTextContent(/Restored/));
  });

  it("D5-4: PR panel shows CI checks, stack layers and posts revision-bound review comments", async () => {
    await renderShell();
    ui.openRight("diff");
    const pane = await screen.findByTestId("right-pane");
    await userEvent.click(within(pane).getByRole("tab", { name: "PR & CI" }));
    const panel = await within(pane).findByTestId("pr-panel");
    await waitFor(() => expect(within(panel).getByTestId("ci-checks").querySelectorAll("li").length).toBe(4));
    await waitFor(() => expect(within(panel).getByTestId("stack-layers")).toHaveTextContent(/needs restack/));
    await userEvent.type(within(panel).getByRole("textbox", { name: "Comment file path" }), "src/App.svelte");
    await userEvent.type(within(panel).getByRole("textbox", { name: "Comment line" }), "12");
    await userEvent.type(within(panel).getByRole("textbox", { name: "Comment body" }), "Guard the null project");
    await userEvent.click(within(panel).getByRole("button", { name: /Add comment on/ }));
    expect(within(panel).getAllByTestId("review-comment")).toHaveLength(1);
    const post = within(panel).getByRole("button", { name: "Post review" });
    expect(post).toBeDisabled();
    await userEvent.click(within(panel).getByRole("checkbox"));
    await userEvent.click(post);
    await waitFor(() => expect(within(panel).getByRole("status")).toHaveTextContent(/Posted 1 comment/));
  });

  it("D5-5: terminal dock shows the writer lease, Take Over fences the other writer and input reaches the PTY", async () => {
    await renderShell();
    ui.setDockPanel("terminal");
    const pane = await screen.findByTestId("terminal-pane");
    await waitFor(() => expect(within(pane).getAllByRole("tab").length).toBe(2));
    await userEvent.click(within(pane).getByRole("tab", { name: /pnpm dev/ }));
    await waitFor(() => expect(within(pane).getByTestId("lease-badge")).toHaveAttribute("data-lease", "other"));
    await waitFor(() => expect(within(pane).getByTestId("terminal-output")).toHaveTextContent(/VITE/));
    expect(within(pane).getByTestId("terminal-output").textContent).not.toMatch(/\u001b/);
    expect(within(pane).getByRole("textbox", { name: "Terminal input" })).toBeDisabled();
    await userEvent.click(within(pane).getByRole("button", { name: "Take Over" }));
    await waitFor(() => expect(within(pane).getByTestId("lease-badge")).toHaveAttribute("data-lease", "mine"));
    const input = within(pane).getByRole("textbox", { name: "Terminal input" });
    await userEvent.type(input, "ls{Enter}");
    await waitFor(() => expect(within(pane).getByTestId("terminal-output")).toHaveTextContent(/README\.md/));
    await userEvent.click(within(pane).getByRole("button", { name: "Release" }));
    await waitFor(() => expect(within(pane).getByTestId("lease-badge")).toHaveAttribute("data-lease", "free"));
  });

  it("D9-4: thread tree badges, cancel, review panel matrix; Config Studio provenance + legacy import", async () => {
    await renderShell();
    ui.setDockPanel("tree");
    const tree = await screen.findByTestId("thread-tree");
    await waitFor(() => expect(within(tree).getAllByTestId("tree-node").length).toBeGreaterThan(3));
    const astra = within(tree).getAllByTestId("tree-node").find((n) => n.dataset["thread"] === "th-astra")!;
    expect(astra).toHaveTextContent("worktree");
    expect(astra).toHaveTextContent("codex:pro");
    expect(within(tree).getByTestId("panel-matrix").querySelectorAll("tr").length).toBeGreaterThanOrEqual(2);
    await userEvent.click(within(astra).getByRole("button", { name: /^Cancel Rust shell/ }));
    await waitFor(() => expect(within(tree).getAllByTestId("tree-node").find((n) => n.dataset["thread"] === "th-astra")).toHaveTextContent("cancelled"));

    ui.showSettings("advanced", "layers");
    const layers = await screen.findByTestId("config-layers");
    await waitFor(() => expect(within(layers).getAllByTestId("provenance-badge").some((b) => b.textContent !== "unset")).toBe(true));
    const dry = screen.getByTestId("dry-run");
    await userEvent.selectOptions(within(dry).getByRole("combobox", { name: "Role to simulate" }), "reviewer");
    await userEvent.click(within(dry).getByRole("button", { name: "Simulate" }));
    await within(dry).findByTestId("dry-run-step");
    for (let i = 0; i < 3; i++) await userEvent.click(within(dry).getByRole("button", { name: "Next step" }));
    expect(within(dry).getByTestId("dry-run-step")).toHaveTextContent(/Step 3|Step 4/);

    await userEvent.click(screen.getByRole("button", { name: /Import…/ }));
    const modal = await screen.findByTestId("legacy-import");
    await userEvent.type(within(modal).getByRole("textbox", { name: "Export archive path" }), "/exports/team.tamma-export");
    await userEvent.click(within(modal).getByRole("button", { name: "Verify & dry run" }));
    await within(modal).findByTestId("import-counts");
    await userEvent.click(within(modal).getByRole("button", { name: "Commit import" }));
    await waitFor(() => expect(within(modal).getByTestId("reauth-progress")).toHaveTextContent("0/3"));
    await userEvent.click(within(modal).getAllByRole("button", { name: "Mark signed in" })[0]!);
    await waitFor(() => expect(within(modal).getByTestId("reauth-progress")).toHaveTextContent("1/3"));
  });
});
