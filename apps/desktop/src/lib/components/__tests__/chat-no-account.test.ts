/**
 * Benchmark of 2026-12-19: antigravity, claude, codex and opencode were out of usage and the
 * account Tamma moved to had a past-due payment. The chat said "Check your provider connection
 * in Settings": the connection was fine. The chat lists every account per provider, why it
 * can't run and when it resets; the provider status shows the same state.
 */
import { cleanup, render, screen, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { MessageItem, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents, providerHealthText } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import { usage } from "../../stores/usage.svelte";
import { formatResetTime, type LimitAccount } from "../../usage/limits";
import { healthRows } from "../../usage/provider-health";
import OrcRow from "../canvas/OrcRow.svelte";
import StatusBar from "../status/StatusBar.svelte";

const NOW = new Date(2026, 11, 19, 2, 0);
const AGY_BACK = new Date(2026, 11, 19, 17, 46).getTime();
const OPENCODE_BACK = new Date(2026, 11, 22, 9, 0).getTime();

/** The hub's per-account list, as the benchmark's accounts were. */
const ACCOUNTS = [
  { account_id: "opencode", provider: "OpenCode", name: "opencode", state: "out", code: null, resets_at_ms: OPENCODE_BACK },
  { account_id: "claude", provider: "Claude", name: "claude", state: "out", code: null, resets_at_ms: null },
  { account_id: "claude-Hamza", provider: "Claude", name: "claude Hamza", state: "cannot_run", code: "billing_past_due", resets_at_ms: null },
  { account_id: "codex", provider: "Codex", name: "codex", state: "out", code: null, resets_at_ms: null },
  { account_id: "antigravity", provider: "Antigravity", name: "antigravity", state: "out", code: null, resets_at_ms: AGY_BACK },
];
const TEXT = "OpenCode is out of weekly usage.\nOpenCode: opencode (out until Dec 22 09:00)";

let seq = 0;
function stored(type: string, payload: Record<string, unknown>): StoredEvent {
  seq += 1;
  return { seq: String(seq), event_id: `e-${seq}`, type, schema_version: 1, recorded_at: "2026-12-19T02:00:00Z", correlation_id: `c-${seq}`, payload, tags: [] };
}

function reply(failure: string, quota: Record<string, unknown>): MessageItem {
  const s = initialDaemonState();
  applyStoredEvents(s, [stored("ORC.MESSAGE.APPENDED", { projectId: "roombook", text: TEXT, author: "orc", failure, quota })], true, [] as Effect[]);
  const row = s.threads["roombook"]?.find((r) => r.kind === "message") as MessageItem | undefined;
  return row!;
}

beforeEach(() => {
  vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  i18n.setExperimental([]);
  i18n.setLocale("en");
  Object.assign(daemon.state, initialDaemonState());
});

describe("no account can answer the chat", () => {
  it("lists every account per provider with why and when it resets, not the connection", () => {
    const row = reply("quota_exhausted", { workflow_id: "orc-roombook", account_id: "opencode", provider: "OpenCode", accounts: ACCOUNTS });
    expect(row.accounts?.map((a) => [a.accountId, a.state, a.code])).toEqual([
      ["opencode", "out", null],
      ["claude", "out", null],
      ["claude-Hamza", "cannot_run", "billing_past_due"],
      ["codex", "out", null],
      ["antigravity", "out", null],
    ]);
    render(OrcRow, { props: { item: row } });
    expect(screen.queryByText(/Check your provider connection/)).toBeNull();
    const list = screen.getByTestId("provider-status-list");
    expect(list).toHaveTextContent("No account can take this right now");
    const claude = within(list).getByTestId("provider-status-Claude");
    expect(claude).toHaveTextContent("Claude");
    expect(claude).toHaveTextContent("claude: out of usage");
    expect(claude).toHaveTextContent("claude Hamza: payment past due");
    expect(within(list).getByTestId("provider-status-Antigravity")).toHaveTextContent(`antigravity: out until ${formatResetTime(AGY_BACK)}`);
    expect(within(list).getByTestId("provider-status-OpenCode")).toHaveTextContent(`opencode: out until ${formatResetTime(OPENCODE_BACK)}`);
    expect(within(list).getByTestId("provider-status-Codex")).toHaveTextContent("codex: out of usage");
  });

  it("lists accounts refused for billing or sign-in, in Arabic too", () => {
    const row = reply("providers_unavailable", {
      accounts: [ACCOUNTS[2], { account_id: "kimi", provider: "Kimi", name: "kimi", state: "sign_in", code: null, resets_at_ms: null }],
    });
    render(OrcRow, { props: { item: row } });
    expect(screen.queryByText(/Check your provider connection/)).toBeNull();
    const list = screen.getByTestId("provider-status-list");
    expect(within(list).getByTestId("provider-status-Claude")).toHaveTextContent("claude Hamza: payment past due");
    expect(within(list).getByTestId("provider-status-Kimi")).toHaveTextContent("kimi: needs sign-in");
    cleanup();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(OrcRow, { props: { item: row } });
    expect(screen.getByTestId("provider-status-list")).toHaveTextContent(i18n.t("chat.accounts.billing_past_due"));
    expect(i18n.t("chat.accounts.billing_past_due")).not.toBe("payment past due");
  });

  it("says which file keeps a tool from starting", () => {
    const detail = "Tamma did not start Codex: your Codex hooks.json has a hook.";
    const row = reply("providers_unavailable", {
      accounts: [{ account_id: "codex", provider: "Codex", name: "codex", state: "cannot_run", code: "own_tool_settings", detail, resets_at_ms: null }],
    });
    render(OrcRow, { props: { item: row } });
    expect(screen.getByTestId("provider-status-Codex")).toHaveTextContent(`codex: ${detail}`);
  });

  it("keeps a stopped or waiting run's own next step under the list, in English and Arabic", () => {
    const note = (kind: string, hint: string): MessageItem => {
      const s = initialDaemonState();
      applyStoredEvents(
        s,
        [stored("ORC.MESSAGE.APPENDED", { projectId: "roombook", text: TEXT, author: "orc", kind, failure: "providers_unavailable", quota: { accounts: [ACCOUNTS[2]], hint } })],
        true,
        [] as Effect[],
      );
      return s.threads["roombook"]!.find((r) => r.kind === "message") as MessageItem;
    };
    const cases: [string, string, RegExp][] = [
      ["run.stopped", "stopped", /press Continue/],
      ["run.waiting_limits", "waiting_auto", /goes on by itself/],
      ["run.waiting_limits", "waiting_manual", /press Try again/],
    ];
    for (const [kind, hint, says] of cases) {
      render(OrcRow, { props: { item: note(kind, hint) } });
      const list = screen.getByTestId("provider-status-list");
      expect(list).toHaveTextContent(says);
      // Not the chat reply's hint: nothing was "saved" for a run note.
      expect(list).not.toHaveTextContent(/Your message was saved/);
      cleanup();
    }
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(OrcRow, { props: { item: note("run.stopped", "stopped") } });
    expect(screen.getByTestId("provider-status-list")).toHaveTextContent(i18n.t("chat.accounts.hintStopped"));
    expect(i18n.t("chat.accounts.hintStopped")).not.toMatch(/Continue/);
  });

  it("keeps the saved-message hint for a chat reply no account could answer", () => {
    const row = reply("providers_unavailable", { accounts: [ACCOUNTS[2]] });
    render(OrcRow, { props: { item: row } });
    expect(screen.getByTestId("provider-status-list")).toHaveTextContent(/Your message was saved/);
  });

  it("keeps the plain reason for a stop that lists no accounts", () => {
    const row = reply("quota_exhausted", { workflow_id: "orc-roombook", account_id: "opencode" });
    expect(row.accounts ?? []).toEqual([]);
    render(OrcRow, { props: { item: row } });
    expect(screen.getByTestId("quota-reason")).toHaveTextContent("OpenCode is out of weekly usage.");
  });
});

describe("the provider status shows the same state", () => {
  function acct(id: string, provider: string, label: string, extra: Partial<LimitAccount> = {}): LimitAccount {
    return { id, provider, label, plan: "", authProfile: "", environment: "local", status: "standby", windows: [], credits: [], stale: false, unavailable: false, checkedAt: null, ...extra };
  }

  it("names an account refused for its billing as such in the status bar and the chat note", async () => {
    const hamza = acct("claude-Hamza", "claude", "Hamza", { status: "cannot_run", reason: "cannot_run", code: "billing_past_due" });
    expect(healthRows([hamza])[0]).toMatchObject({ kind: "cannot_run", code: "billing_past_due" });
    usage.snapshot = [hamza];
    render(StatusBar);
    await userEvent.click(screen.getByTestId("provider-health"));
    const pop = await screen.findByTestId("provider-health-popover");
    expect(within(pop).getByTestId("provider-health-state")).toHaveTextContent("Payment past due");
    expect(
      providerHealthText({ event: "cannot_run", code: "billing_past_due", account: { accountId: "claude-Hamza", provider: "claude", account: "Hamza" }, fallback: null }),
    ).toContain("a payment is past due");
  });
});
