import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import type { Effect } from "../../stores/reducer";
import type { StoredEvent } from "../../ipc/types";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { usage } from "../../stores/usage.svelte";
import { normalizeQuotaSnapshot, type LimitAccount } from "../../usage/limits";
import { healthKind, healthRows, issueCount } from "../../usage/provider-health";
import StatusBar from "./StatusBar.svelte";

function acct(id: string, provider: string, label: string, extra: Partial<LimitAccount> = {}): LimitAccount {
  return {
    id,
    provider,
    label,
    plan: "",
    authProfile: "",
    environment: "local",
    status: "standby",
    windows: [],
    credits: [],
    stale: false,
    unavailable: false,
    checkedAt: null,
    ...extra,
  };
}

// Reset times show relative to "now" (`Fri 18 Dec 19:00` a week or more away), so every test pins
// the clock: Mon 30 Nov 2026, 12:00 local time, whatever day CI runs on.
const NOW = new Date(2026, 10, 30, 12, 0);
beforeEach(() => {
  vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
});
afterEach(() => {
  vi.useRealTimers();
});

const resets = new Date(2026, 11, 18, 19, 0).getTime();
const out = (resetsAt: number | null) => ({ state: "out" as const, usedPct: 100, window: "weekly", resetsAt, source: "exact" as const, checkedAt: null, stale: false });

const accounts: LimitAccount[] = [
  acct("claude-msd", "claude", "claude-msd", { status: "active" }),
  acct("kimi", "kimi", "kimi-code", { status: "exhausted", limit: out(resets) }),
  acct("codex", "codex", "Work", { reason: "auth_required", checkEnabled: false }),
  acct("gemini", "Gemini", "Ultra", { status: "cooldown" }),
  acct("agy", "antigravity", "Team", { status: "cannot_run", reason: "cannot_run", code: "multiline_through_batch_shim" }),
  acct("glm", "GLM", "Work", { limit: { ...out(resets), state: "near", usedPct: 92 } }),
  acct("pi", "Pi", "", { checkEnabled: false }),
];

describe("provider health model", () => {
  it("names each account's exact issue and counts only accounts that cannot take work", () => {
    expect(accounts.map(healthKind)).toEqual(["ok", "out", "sign_in", "unreachable", "cannot_run", "near", "off"]);
    expect(healthKind(acct("x", "antigravity", "x", { status: "cannot_run", reason: "cannot_run", code: "agy_sign_in_unconfirmed" }))).toBe("sign_in");
    const rows = healthRows(accounts);
    expect(issueCount(rows)).toBe(4);
    // Issues first, then nearly used up, ready, off.
    expect(rows.map((r) => r.kind)).toEqual(["sign_in", "out", "unreachable", "cannot_run", "near", "ok", "off"]);
    expect(rows.find((r) => r.id === "kimi")).toMatchObject({ name: "kimi-code", resetsAt: resets });
    expect(rows.find((r) => r.id === "claude-msd")).toMatchObject({ inUse: true });
    expect(healthRows([{ ...accounts[0]!, status: "removed" }])).toEqual([]);
    expect(issueCount(healthRows([accounts[0]!, accounts[5]!]))).toBe(0);
  });

  it("counts an account whose own harness hides Tamma's tools as needing attention until it clears", () => {
    const [hidden, clear] = normalizeQuotaSnapshot({
      accounts: [
        { instance_id: "opencode", status: "active", enabled: true, windows: [], tools_hidden: { reason: "never_listed", since_ms: 5 } },
        { instance_id: "claude", status: "standby", enabled: true, windows: [], tools_hidden: null },
      ],
    });
    expect(hidden).toMatchObject({ id: "opencode", toolsHidden: "never_listed" });
    expect(clear).toMatchObject({ id: "claude", toolsHidden: null });
    expect(healthKind(hidden!)).toBe("tools_hidden");
    expect(healthKind(clear!)).toBe("ok");
    const rows = healthRows([clear!, hidden!]);
    expect(rows.map((r) => r.kind)).toEqual(["tools_hidden", "ok"]);
    expect(issueCount(rows)).toBe(1);
    // A harder issue wins; turned off is quiet.
    expect(healthKind({ ...hidden!, status: "exhausted" })).toBe("out");
    expect(healthKind({ ...hidden!, enabled: false })).toBe("off");
  });

  it("calls a turned-off or signed-out account what the Orchestrator calls it", () => {
    // Turned off wins over whatever it last said: the Orchestrator never tells about it.
    expect(healthKind(acct("x", "kimi", "x", { enabled: false, status: "exhausted", limit: out(resets) }))).toBe("off");
    expect(healthKind(acct("x", "codex", "x", { enabled: false, reason: "auth_required", checkEnabled: false }))).toBe("off");
    const [off, signedOut] = normalizeQuotaSnapshot({
      accounts: [
        { instance_id: "glm", status: "cooldown", enabled: false, check_enabled: false, windows: [] },
        { instance_id: "codex", status: "standby", enabled: true, check_enabled: false, unavailable: { reason: "auth_required" }, windows: [] },
      ],
    });
    expect(off).toMatchObject({ id: "glm", enabled: false });
    expect(healthKind(off!)).toBe("off");
    expect(signedOut).toMatchObject({ id: "codex", enabled: true, reason: "auth_required" });
    expect(healthKind(signedOut!)).toBe("sign_in");
    expect(issueCount(healthRows([off!, signedOut!]))).toBe(1);
  });
});

describe("status bar provider health", () => {
  beforeEach(() => {
    Object.assign(daemon.state, initialDaemonState());
    daemon.connection.native = false;
    vi.spyOn(daemon, "request").mockResolvedValue(null);
    vi.spyOn(usage, "refresh").mockResolvedValue();
  });
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    usage.snapshot = null;
    ui.view = "orc";
    i18n.setLocale("en");
    i18n.setExperimental([]);
  });

  it("shows a green check and no number when every account is ready", () => {
    usage.snapshot = [accounts[0]!, accounts[5]!];
    render(StatusBar);
    const button = screen.getByTestId("provider-health");
    expect(button).toHaveAttribute("data-issues", "0");
    expect(button).toHaveAccessibleName("Providers: all ready");
    expect(button.className).toMatch(/text-ok/);
    expect(screen.queryByTestId("provider-health-count")).toBeNull();
    // One provider control: the separate ⇆ switch counter is gone.
    expect(screen.queryByTestId("failover-indicator")).toBeNull();
  });

  it("shows the number of accounts with an issue and lists every account with its own icon, colour and reset time", async () => {
    usage.snapshot = accounts;
    daemon.state.accounts = [];
    daemon.state.failover = [
      { id: "f1", at: new Date(2026, 11, 7, 14, 2).getTime(), from: "kimi", to: "claude-msd", reason: "exhausted", task: "" },
    ];
    render(StatusBar);
    const button = screen.getByTestId("provider-health");
    expect(screen.getByTestId("provider-health-count")).toHaveTextContent("4");
    expect(button).toHaveAccessibleName("Providers: 4 need attention");

    await userEvent.click(button);
    const pop = await screen.findByTestId("provider-health-popover");
    expect(within(pop).getByTestId("provider-health-summary")).toHaveTextContent("4 need attention");
    const rows = within(pop).getAllByTestId("provider-health-row");
    expect(rows.map((r) => r.dataset["account"])).toEqual(["codex", "kimi", "gemini", "agy", "glm", "claude-msd", "pi"]);
    const state = (id: string) => within(rows.find((r) => r.dataset["account"] === id)!).getByTestId("provider-health-state");
    expect(state("kimi")).toHaveTextContent(/^Out until Fri 18 Dec 19:00$/);
    expect(state("kimi").className).toMatch(/text-danger/);
    expect(state("codex")).toHaveTextContent("Needs sign-in");
    expect(state("codex").className).toMatch(/text-warn/);
    expect(state("gemini")).toHaveTextContent("Not responding");
    expect(state("gemini").className).toMatch(/text-info/);
    expect(state("agy")).toHaveTextContent("Can't run");
    expect(state("glm")).toHaveTextContent(/^Nearly used up · resets/);
    expect(state("claude-msd")).toHaveTextContent("In use");
    expect(state("pi")).toHaveTextContent("Turned off");
    // Each issue kind draws a different icon.
    const icons = rows.map((r) => r.querySelector("svg")?.innerHTML ?? "");
    expect(new Set(icons).size).toBe(rows.length);
    // The recent switches live here now.
    expect(within(pop).getByTestId("provider-health-switch")).toHaveTextContent("kimi-code → claude-msd");
    expect(within(pop).getByTestId("provider-health-switch")).toHaveTextContent("ran out · 14:02");

    await fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    await waitFor(() => expect(screen.queryByTestId("provider-health-popover")).toBeNull());
  });

  it("shows an account whose own plugins hide Tamma's tools as an issue with a hint", async () => {
    usage.snapshot = [accounts[0]!, acct("opencode", "opencode", "Work", { toolsHidden: "tools_stripped" })];
    render(StatusBar);
    const button = screen.getByTestId("provider-health");
    expect(button).toHaveAttribute("data-issues", "1");
    expect(screen.getByTestId("provider-health-count")).toHaveTextContent("1");
    await userEvent.click(button);
    const pop = await screen.findByTestId("provider-health-popover");
    const row = within(pop).getAllByTestId("provider-health-row")[0]!;
    expect(row.dataset["kind"]).toBe("tools_hidden");
    const state = within(row).getByTestId("provider-health-state");
    expect(state).toHaveTextContent("Tamma's tools hidden");
    expect(state.className).toMatch(/text-warn/);
    // The hint is visible text the row is described by (keyboard and screen readers too).
    const hint = within(row).getByTestId("provider-health-hint");
    expect(hint).toHaveTextContent(/Tamma doesn't change that config/);
    expect(row).toHaveAccessibleDescription(/Tamma doesn't change that config/);
    // Other rows carry no hint.
    expect(within(pop).getAllByTestId("provider-health-hint")).toHaveLength(1);
  });

  it("lists a quota failover once among the recent switches, with no banner", async () => {
    usage.snapshot = accounts;
    daemon.state.accounts = [];
    const recorded_at = new Date(2026, 11, 7, 9, 41).toISOString();
    let n = 0;
    const stored = (type: string, payload: Record<string, unknown>): StoredEvent => {
      n += 1;
      return { seq: String(n), event_id: `q-${n}`, type, schema_version: 1, recorded_at, correlation_id: `c-${n}`, payload, tags: [] };
    };
    const fx: Effect[] = [];
    applyStoredEvents(daemon.state, [], true, fx);
    applyStoredEvents(
      daemon.state,
      [
        stored("PROVIDER.FAILOVER.TRIGGERED", { workflowId: "w1", from: "kimi", to: "claude-msd", cause: "exhausted" }),
        stored("PROVIDER_FAILOVER.QUOTA.FELL_BACK", { workflowId: "w1", mode: "automatic", fromAccountId: "kimi", fromReason: "out_of_usage", toAccountId: "claude-msd" }),
        stored("PROVIDER.QUOTA.EXHAUSTED", { accountId: "kimi", provider: "kimi", account: "kimi-code", status: "exhausted", to: "claude-msd", workflowId: "w1" }),
        stored("CONTEXT_HANDOFF.PREPARE.SUCCEEDED", { workflowId: "w1", targetInstanceId: "claude-msd", fromInstanceId: "kimi" }),
      ],
      false,
      fx,
    );
    expect(fx.filter((e) => e.type === "notice")).toEqual([]);
    expect(daemon.state.failover).toMatchObject([{ from: "kimi", to: "claude-msd", reason: "exhausted", carried: true }]);
    render(StatusBar);
    await userEvent.click(screen.getByTestId("provider-health"));
    const pop = await screen.findByTestId("provider-health-popover");
    const switches = within(pop).getAllByTestId("provider-health-switch");
    expect(switches).toHaveLength(1);
    expect(switches[0]).toHaveTextContent("kimi-code → claude-msd");
    expect(switches[0]).toHaveTextContent("ran out · 09:41");
  });

  it("shows a plain notice and recent switch when a chosen model is skipped for unenforced restrictions", async () => {
    usage.snapshot = accounts;
    daemon.state.accounts = [];
    const recorded_at = new Date(2026, 11, 16, 14, 10).toISOString();
    const ev = (seq: string, type: string, payload: Record<string, unknown>): StoredEvent => ({
      seq,
      event_id: `r-${seq}`,
      type,
      schema_version: 1,
      recorded_at,
      correlation_id: `c-${seq}`,
      payload,
      tags: [],
    });
    applyStoredEvents(
      daemon.state,
      [
        ev("1", "PROVIDER_FAILOVER.RESTRICTIONS.SKIPPED", {
          workflowId: "w-brain",
          role: "planner",
          task: "tamma-ai planner step 1",
          fromAccountId: "codex",
          fromModel: "gpt-6.2-astra",
          toAccountId: "claude-msd",
          toModel: "opus",
          reason: "restrictions_unenforced",
        }),
        ev("2", "ORC.MESSAGE.APPENDED", {
          projectId: "default",
          messageId: "m-skip",
          author: "orc",
          kind: "provider.health",
          text: "fallback english text",
          providerHealth: {
            event: "restrictions_skipped",
            account: { accountId: "codex", provider: "codex", account: "codex" },
            fromModel: "gpt-6.2-astra",
            to: { accountId: "claude-msd", provider: "claude", account: "claude-msd" },
            toModel: "opus",
            role: "planner",
            reason: "restrictions_unenforced",
          },
        }),
      ],
      false,
      [],
    );
    expect(daemon.state.failover).toMatchObject([
      { from: "codex", to: "claude-msd", reason: "restrictions_unenforced" },
    ]);
    const msg = daemon.state.threads["default"]?.find((m) => m.kind === "message" && m.id === "r-2");
    expect(msg && msg.kind === "message" ? msg.text : "").toBe(
      "codex (gpt-6.2-astra) was skipped for planner steps because it can't enforce tool allowlists or turn limits; I'm using claude-msd (opus) instead.",
    );
  });

  it("links to Usage & limits and Provider settings", async () => {
    usage.snapshot = accounts;
    render(StatusBar);
    await userEvent.click(screen.getByTestId("provider-health"));
    await userEvent.click(await screen.findByTestId("provider-health-usage"));
    expect(ui.view).toBe("providers");
    expect(ui.usageTab).toBe("limits");
    await waitFor(() => expect(screen.queryByTestId("provider-health-popover")).toBeNull());
    await userEvent.click(screen.getByTestId("provider-health"));
    await userEvent.click(await screen.findByTestId("provider-health-settings"));
    expect(ui.settingsOpen).toBe(true);
    expect(ui.settingsSection).toBe("ai-accounts");
    expect(ui.settingsPage).toBe("accounts");
  });

  it("re-reads the limits when opened, at most every half minute", async () => {
    usage.snapshot = accounts;
    render(StatusBar);
    const button = screen.getByTestId("provider-health");
    await userEvent.click(button);
    await screen.findByTestId("provider-health-popover");
    expect(usage.refresh).toHaveBeenCalledTimes(1);
    expect(usage.refresh).toHaveBeenCalledWith({ force: true });
    await userEvent.click(button);
    await waitFor(() => expect(screen.queryByTestId("provider-health-popover")).toBeNull());
    await userEvent.click(button);
    await screen.findByTestId("provider-health-popover");
    expect(usage.refresh).toHaveBeenCalledTimes(1);
  });

  it("keeps each account name in its own direction in an Arabic switch line", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    usage.snapshot = accounts;
    daemon.state.failover = [{ id: "f1", at: Date.now(), from: "kimi", to: "claude-msd", reason: "exhausted", task: "" }];
    render(StatusBar);
    await userEvent.click(screen.getByTestId("provider-health"));
    const line = within(await screen.findByTestId("provider-health-switch")).getAllByTestId("provider-health-switch-name");
    expect(line.map((b) => [b.tagName, b.textContent])).toEqual([
      ["BDI", "kimi-code"],
      ["BDI", "claude-msd"],
    ]);
    // The line itself follows the app's (right-to-left) direction, not its first name's.
    const span = line[0]!.parentElement!;
    expect(span.hasAttribute("dir")).toBe(false);
    expect(span.textContent?.trim()).toBe("kimi-code ← claude-msd");
  });

  it("speaks Arabic", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    usage.snapshot = accounts;
    render(StatusBar);
    expect(screen.getByTestId("provider-health")).toHaveAccessibleName("المزوّدون: 4 تحتاج انتباهك");
    await userEvent.click(screen.getByTestId("provider-health"));
    const pop = await screen.findByTestId("provider-health-popover");
    expect(pop).toHaveTextContent("يحتاج تسجيل الدخول");
    expect(pop).toHaveTextContent("لا يستجيب");
  });
});
