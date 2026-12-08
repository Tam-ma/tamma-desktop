/**
 * Story D12-8: Fast decisions (TypeSafe Jev) — hidden-by-default flag gating,
 * consent gating & revocation, transient masked key entry (never echoed),
 * per-point mode toggles reaching `config.set_local`, and plain-English
 * decision explanations.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import {
  DECISION_POINT_IDS,
  FAST_DECISIONS_CONSENT_TEXT,
  FAST_DECISIONS_CONSENT_VERSION,
  defaultFastDecisionSettings,
  explainDecision,
  extractFastDecisionSettings,
  type DecisionEvaluationRecord,
} from "../../decisions/fast-decisions";
import { i18n } from "../../i18n/i18n.svelte";
import type { CommandArgs, CommandName, CommandResult, DaemonEvent, StoredEvent } from "../../ipc/types";
import type { ConnectionInfo, EventSink, Transport, Unsubscribe } from "../../ipc/transport";
import { resolveSettingsTarget, searchSettings, settingsSections } from "../../settings/pages";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import FastDecisionsPanel from "../settings/FastDecisionsPanel.svelte";

interface RecordedCall {
  op: string;
  payload: Record<string, unknown>;
}

/** Controllable transport backed by DemoTransport that records every daemon_call and lets tests simulate keychain errors and restarts. */
class DecisionsTestTransport implements Transport {
  readonly name = "decisions-test";
  private inner: DemoTransport;
  private sink: EventSink | null = null;
  readonly calls: RecordedCall[] = [];
  readonly openedUrls: string[] = [];
  keychainError: string | null = null;
  resolveOverride: Record<string, unknown> | null = null;
  verifyResult: { valid: boolean; status: string } = { valid: true, status: "valid" };
  private persistedLocal = new Map<string, unknown>();
  private keyPresent = false;
  private keyLast4: string | null = null;
  private generation = 1;

  constructor(
    private readonly experimental: string[] = [],
    platform?: string,
  ) {
    this.inner = new DemoTransport({
      replyDelayMs: 0,
      experimental,
      ...(platform ? { platform } : {}),
    });
  }

  seedLocal(path: string, value: unknown): void {
    this.persistedLocal.set(path, value);
  }

  seedKey(present: boolean, last4: string | null = present ? "9942" : null): void {
    this.keyPresent = present;
    this.keyLast4 = present ? last4 : null;
  }

  snapshotLocal(): Record<string, unknown> {
    return Object.fromEntries(this.persistedLocal.entries());
  }

  emitEvents(events: StoredEvent[]): void {
    const highWater = events.at(-1)?.seq ?? "0";
    this.sink?.({ kind: "tammad.events", events, highWater, reset: false });
  }

  async connect(): Promise<ConnectionInfo> {
    return this.inner.connect();
  }

  async subscribe(sink: EventSink): Promise<Unsubscribe> {
    this.sink = sink;
    return this.inner.subscribe(sink);
  }

  async request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    if (command === "open_external") {
      this.openedUrls.push((args as CommandArgs<"open_external">).url);
      return null as CommandResult<K>;
    }
    if (command === "daemon_call") {
      const op = (args as CommandArgs<"daemon_call">).op;
      this.calls.push({ op: op.op, payload: { ...(op as Record<string, unknown>) } });

      if (op.op === "decision_key_check") {
        if (this.keychainError) throw new Error(this.keychainError);
        return { present: this.keyPresent, last4: this.keyLast4 } as CommandResult<K>;
      }
      if (op.op === "decision_key_set") {
        if (this.keychainError) throw new Error(this.keychainError);
        const trimmed = op.key.trim();
        this.keyPresent = true;
        this.keyLast4 = trimmed.length >= 8 ? trimmed.slice(-4) : null;
        return { present: true, last4: this.keyLast4 } as CommandResult<K>;
      }
      if (op.op === "decision_key_clear") {
        if (this.keychainError) throw new Error(this.keychainError);
        this.keyPresent = false;
        this.keyLast4 = null;
        return { present: false, last4: null } as CommandResult<K>;
      }
      if (op.op === "decision_key_verify") {
        if (this.keychainError) throw new Error(this.keychainError);
        if (!this.keyPresent) {
          return { valid: false, status: "missing" } as CommandResult<K>;
        }
        return this.verifyResult as CommandResult<K>;
      }
      if (op.op === "config_resolve") {
        if (this.resolveOverride) {
          return this.resolveOverride as CommandResult<K>;
        }
        const defaultPoint = () => ({ mode: "off", thresholds: {}, deadline_ms: 1500, retry_budget: 1 });
        const consent = this.persistedLocal.get("decisions.consent") ?? false;
        const decisions: Record<string, unknown> = {
          consent,
          // The daemon stamps the current consent text version when consent is given.
          consent_version:
            this.persistedLocal.get("decisions.consent_version") ?? (consent === true ? FAST_DECISIONS_CONSENT_VERSION : 0),
          context_mode: this.persistedLocal.get("decisions.context_mode") ?? "full",
          act_enabled: this.persistedLocal.get("decisions.act_enabled") ?? false,
        };
        for (const id of DECISION_POINT_IDS) {
          decisions[id] = this.persistedLocal.get(`decisions.${id}`) ?? defaultPoint();
        }
        return {
          digest: "sha256:test",
          generation: this.generation,
          valid: true,
          diagnostics: [],
          layers: ["builtin", "global", "local"],
          value: { decisions },
        } as CommandResult<K>;
      }
      if (op.op === "config_set_local") {
        this.persistedLocal.set(op.path, op.value);
        if (op.path === "decisions.consent" && op.value === true) {
          this.persistedLocal.set("decisions.consent_version", FAST_DECISIONS_CONSENT_VERSION);
        }
        this.generation += 1;
        return {
          applied: true,
          scope: op.scope ?? "runtime",
          generation: this.generation,
          digest: "sha256:test",
        } as CommandResult<K>;
      }
    }
    return this.inner.request(command, args);
  }

  close(): void {
    this.sink = null;
    this.inner.close();
  }
}

describe("D12-8: Fast decisions is always visible in Settings → Agents (no launch flag)", () => {
  beforeEach(() => {
    localStorage.clear();
    i18n.setExperimental([]);
    ui.load();
    ui.zen = false;
    ui.view = "orc";
    ui.setSettingsSection("ai-accounts");
  });

  afterEach(() => {
    cleanup();
    daemon.stop();
    i18n.setExperimental([]);
  });

  it("shows Fast decisions under Automation next to Autonomy and Approvals without any launch flag, with an Experimental badge", async () => {
    for (const flags of [[], ["arabic"], ["jev"]] as const) {
      const agents = settingsSections(flags).find((s) => s.id === "automation")!;
      const ids = agents.pages.map((p) => p.id);
      expect(ids).toContain("fast-decisions");
      expect(ids.indexOf("fast-decisions")).toBeGreaterThan(ids.indexOf("approvals"));
      const page = agents.pages.find((p) => p.id === "fast-decisions")!;
      expect(page.badge).toBe("Experimental");

      expect(searchSettings("Fast decisions", flags)).toEqual(
        expect.arrayContaining([
          expect.objectContaining({
            section: "automation",
            page: "fast-decisions",
            pageLabel: "Fast decisions (TypeSafe Jev)",
          }),
        ]),
      );
      expect(resolveSettingsTarget("agents", "fast-decisions", flags)).toEqual({
        section: "automation",
        page: "fast-decisions",
      });
    }

    // Rendered Settings shell WITHOUT any experimental flags.
    const transport = new DecisionsTestTransport([]);
    render(App, { props: { transport } });
    await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());

    ui.showSettings("automation", "fast-decisions");
    const hub = await screen.findByTestId("settings-hub");
    expect(screen.getByTestId("settings-content")).toHaveAttribute("data-section", "automation");
    expect(screen.getByTestId("settings-content")).toHaveAttribute("data-page", "fast-decisions");
    expect(within(hub).getByTestId("settings-page-automation-fast-decisions")).toHaveTextContent(
      "Fast decisions (TypeSafe Jev)",
    );
    expect(within(hub).getByTestId("settings-page-automation-fast-decisions")).toHaveTextContent("Experimental");
    expect(await screen.findByTestId("fast-decisions-panel")).toBeInTheDocument();
    expect(screen.getByTestId("settings-page-title")).toHaveTextContent("Fast decisions (TypeSafe Jev)");
    expect(screen.getByTestId("settings-page-badge")).toHaveTextContent("Experimental");
  });
});

describe("D12-8: Consent gating, masked keychain entry, and per-point toggles", () => {
  let transport: DecisionsTestTransport;

  beforeEach(async () => {
    i18n.setExperimental([]);
    transport = new DecisionsTestTransport([], "macos");
    daemon.stop();
    await daemon.start(transport);
    daemon.state.fastDecisions = defaultFastDecisionSettings();
    daemon.state.fastDecisionKeyPresent = null;
    daemon.state.fastDecisionKeyLast4 = null;
    daemon.state.decisionEvaluations = [];
  });

  afterEach(() => {
    cleanup();
    daemon.stop();
    i18n.setExperimental([]);
  });

  it("requires positive consent before enabling points and revokes cleanly even with a saved key", async () => {
    transport.seedKey(true);
    render(FastDecisionsPanel);

    // The consent says plainly that real code and text go to TypeSafe under its data terms.
    expect(await screen.findByTestId("fast-decisions-consent-text")).toHaveTextContent(
      "Fast decisions sends TypeSafe the real code and text each decision you turn on needs, such as parts of files, commands, issue and review text, and log lines, under TypeSafe's published data terms. Known keys and tokens are removed first, and secret files such as .env or SSH keys are never sent.",
    );
    expect(screen.getByTestId("fast-decisions-consent-text").textContent).not.toMatch(/never code|abstract counts/i);
    expect(screen.getByTestId("fast-decisions-consent-text")).toHaveTextContent(
      FAST_DECISIONS_CONSENT_TEXT,
    );
    const acceptBtn = screen.getByTestId("fast-decisions-consent-accept");
    expect(acceptBtn).toBeDisabled();

    // Points tab disables all 7 switches while consent is false; P1 and P2 say they need full context.
    await userEvent.click(screen.getByTestId("fast-decisions-tab-points"));
    expect(screen.getByTestId("fast-decisions-consent-gate-notice")).toBeInTheDocument();
    for (const id of ["P1", "P2"]) {
      expect(screen.getByTestId(`fast-decision-full-only-${id}`)).toHaveTextContent(
        "Asked only with full context. In privacy mode it stays on your device and sends nothing.",
      );
    }
    expect(screen.queryByTestId("fast-decision-full-only-P3")).toBeNull();
    for (const id of DECISION_POINT_IDS) {
      const row = screen.getByTestId(`fast-decision-point-${id}`);
      expect(within(row).getByRole("switch")).toBeDisabled();
      expect(screen.getByTestId(`fast-decision-mode-${id}`)).toBeDisabled();
    }

    // Store-level guard also refuses writing a non-off point before consent.
    await expect(
      daemon.setFastDecisionPoint("P4", {
        mode: "observe",
        thresholds: {},
        deadline_ms: 1500,
        retry_budget: 1,
        role_models: {},
      }),
    ).rejects.toThrow(/consent/i);
    expect(transport.calls.filter((c) => c.op === "config_set_local")).toHaveLength(0);

    // Explicitly check the acknowledgement and accept consent.
    await userEvent.click(screen.getByTestId("fast-decisions-tab-setup"));
    await userEvent.click(screen.getByTestId("fast-decisions-consent-checkbox"));
    expect(screen.getByTestId("fast-decisions-consent-accept")).toBeEnabled();
    await userEvent.click(screen.getByTestId("fast-decisions-consent-accept"));

    await waitFor(() =>
      expect(screen.getByTestId("fast-decisions-consent-pill")).toHaveTextContent("Consent accepted"),
    );
    expect(transport.calls).toContainEqual({
      op: "config_set_local",
      payload: { op: "config_set_local", path: "decisions.consent", value: true },
    });

    // Revoking consent writes decisions.consent = false while key remains saved.
    await userEvent.click(screen.getByTestId("fast-decisions-consent-revoke"));
    await waitFor(() =>
      expect(screen.getByTestId("fast-decisions-consent-pill")).toHaveTextContent("Consent required"),
    );
    expect(screen.getByTestId("fast-decisions-key-pill")).toHaveTextContent("Key saved");
    expect(transport.calls).toContainEqual({
      op: "config_set_local",
      payload: { op: "config_set_local", path: "decisions.consent", value: false },
    });
  });

  it("does not count a consent given under the old consent text until it is given again", async () => {
    transport.seedKey(true);
    transport.seedLocal("decisions.consent", true);
    transport.seedLocal("decisions.consent_version", 1);
    render(FastDecisionsPanel);

    expect(await screen.findByTestId("fast-decisions-consent-renew")).toBeInTheDocument();
    expect(screen.getByTestId("fast-decisions-consent-pill")).toHaveTextContent("Consent required");
    expect(daemon.state.fastDecisions.consent).toBe(false);
    expect(
      extractFastDecisionSettings({ value: { decisions: { consent: true } } }).consent,
    ).toBe(false);
    expect(
      extractFastDecisionSettings({
        value: { decisions: { consent: true, consent_version: FAST_DECISIONS_CONSENT_VERSION } },
      }).consent,
    ).toBe(true);

    await userEvent.click(screen.getByTestId("fast-decisions-consent-checkbox"));
    await userEvent.click(screen.getByTestId("fast-decisions-consent-accept"));
    await waitFor(() =>
      expect(screen.getByTestId("fast-decisions-consent-pill")).toHaveTextContent("Consent accepted"),
    );
    expect(screen.queryByTestId("fast-decisions-consent-renew")).not.toBeInTheDocument();
  });

  it("sends full context by default and offers abstract as an opt-in privacy mode", async () => {
    render(FastDecisionsPanel);
    const privacy = (await screen.findByTestId("fast-decisions-privacy-mode")) as HTMLInputElement;
    expect(daemon.state.fastDecisions.contextMode).toBe("full");
    expect(privacy.checked).toBe(false);

    await userEvent.click(privacy);
    await waitFor(() => expect(daemon.state.fastDecisions.contextMode).toBe("abstract"));
    expect(transport.calls).toContainEqual({
      op: "config_set_local",
      payload: { op: "config_set_local", path: "decisions.context_mode", value: "abstract" },
    });
    await userEvent.click(privacy);
    await waitFor(() => expect(daemon.state.fastDecisions.contextMode).toBe("full"));
  });

  it("supports save, last-4 display, check key, replace, confirmed remove, get-a-key link, platform labels, and never echoes the secret", async () => {
    const secret = "ts_test_fake_key_9942";
    const replacement = "ts_test_fake_key_7788";
    const { container, unmount } = render(FastDecisionsPanel);

    // Get a key opens https://console.typesafe.ai/settings/keys via openExternal.
    await userEvent.click(await screen.findByTestId("fast-decisions-get-key"));
    expect(transport.openedUrls).toEqual(["https://console.typesafe.ai/settings/keys"]);

    const input = (await screen.findByTestId("fast-decisions-key-input")) as HTMLInputElement;
    expect(input.type).toBe("password");
    expect(input.getAttribute("autocomplete")).toBe("off");

    await userEvent.type(input, secret);
    await userEvent.click(screen.getByTestId("fast-decisions-key-save"));

    await waitFor(() => expect(screen.getByTestId("fast-decisions-key-pill")).toHaveTextContent("Key saved"));
    expect(screen.getByTestId("fast-decisions-key-saved-label")).toHaveTextContent("Key saved in your Keychain");
    expect(screen.getByTestId("fast-decisions-key-last4")).toHaveTextContent("••••9942");

    // Full key is never displayed back anywhere or stored in daemon.state.
    expect(container.textContent).not.toContain(secret);
    expect(JSON.stringify(daemon.state)).not.toContain(secret);

    expect(transport.calls).toContainEqual({
      op: "decision_key_set",
      payload: { op: "decision_key_set", key: secret },
    });

    // Check key calls decision_key_verify and shows plain English results.
    transport.verifyResult = { valid: true, status: "valid" };
    await userEvent.click(screen.getByTestId("fast-decisions-key-check"));
    expect(await screen.findByTestId("fast-decisions-key-check-result")).toHaveTextContent("Key works");
    expect(transport.calls.some((c) => c.op === "decision_key_verify")).toBe(true);

    transport.verifyResult = { valid: false, status: "rejected" };
    await userEvent.click(screen.getByTestId("fast-decisions-key-check"));
    expect(await screen.findByTestId("fast-decisions-key-check-result")).toHaveTextContent(
      "TypeSafe rejected this key",
    );

    // Replace key reveals masked input and updates stored key + last 4 without leaking.
    await userEvent.click(screen.getByTestId("fast-decisions-key-replace"));
    const replaceInput = (await screen.findByTestId("fast-decisions-key-input")) as HTMLInputElement;
    expect(replaceInput.type).toBe("password");
    expect(replaceInput.value).toBe("");
    await userEvent.type(replaceInput, replacement);
    await userEvent.click(screen.getByTestId("fast-decisions-key-save"));
    await waitFor(() => expect(screen.getByTestId("fast-decisions-key-last4")).toHaveTextContent("••••7788"));
    expect(container.textContent).not.toContain(replacement);
    expect(JSON.stringify(daemon.state)).not.toContain(replacement);

    // Remove key asks for confirmation first; Cancel keeps the key.
    await userEvent.click(screen.getByTestId("fast-decisions-key-clear"));
    expect(await screen.findByTestId("fast-decisions-key-remove-confirm")).toBeInTheDocument();
    expect(transport.calls.some((c) => c.op === "decision_key_clear")).toBe(false);
    await userEvent.click(screen.getByTestId("fast-decisions-key-clear-cancel"));
    expect(screen.queryByTestId("fast-decisions-key-remove-confirm")).toBeNull();
    expect(screen.getByTestId("fast-decisions-key-pill")).toHaveTextContent("Key saved");

    // Confirming remove calls decision_key_clear.
    await userEvent.click(screen.getByTestId("fast-decisions-key-clear"));
    await userEvent.click(await screen.findByTestId("fast-decisions-key-clear-confirm"));
    await waitFor(() => expect(screen.getByTestId("fast-decisions-key-pill")).toHaveTextContent("No key"));
    expect(transport.calls.some((c) => c.op === "decision_key_clear")).toBe(true);

    // Denied keychain error never echoes the typed key.
    transport.keychainError = `OS credential store unavailable while saving ${secret}`;
    const retryInput = (await screen.findByTestId("fast-decisions-key-input")) as HTMLInputElement;
    await userEvent.type(retryInput, secret);
    await userEvent.click(screen.getByTestId("fast-decisions-key-save"));
    const err = await screen.findByTestId("fast-decisions-key-error");
    expect(err.textContent).not.toContain(secret);

    // Unmounting clears transient input state.
    unmount();
    transport.keychainError = null;
    render(FastDecisionsPanel);
    const freshInput = (await screen.findByTestId("fast-decisions-key-input")) as HTMLInputElement;
    expect(freshInput.value).toBe("");
  });

  it("shows platform-appropriate secret store names for macOS, Windows, and Linux", async () => {
    for (const [platform, expected] of [
      ["macos", "Key saved in your Keychain"],
      ["windows", "Key saved in your Credential Manager"],
      ["linux", "Key saved in your system keyring"],
    ] as const) {
      cleanup();
      daemon.stop();
      const t = new DecisionsTestTransport([], platform);
      t.seedKey(true, "1234");
      await daemon.start(t);
      render(FastDecisionsPanel);
      expect(await screen.findByTestId("fast-decisions-key-saved-label")).toHaveTextContent(expected);
      expect(screen.getByTestId("fast-decisions-key-last4")).toHaveTextContent("••••1234");
    }
  });

  it("toggles individual points without touching neighbors, gates act on calibrated thresholds, and saves P3 model pairs", async () => {
    transport.seedLocal("decisions.consent", true);
    transport.seedLocal("decisions.P4", {
      mode: "off",
      thresholds: { noul_certainty: 0.8 },
      deadline_ms: 1500,
      retry_budget: 1,
    });
    transport.seedLocal("decisions.P3", {
      mode: "off",
      thresholds: { small: 0.85, large: 0.85 },
      deadline_ms: 1500,
      retry_budget: 1,
    });
    render(FastDecisionsPanel);

    await waitFor(() =>
      expect(screen.getByTestId("fast-decisions-consent-pill")).toHaveTextContent("Consent accepted"),
    );
    await userEvent.click(screen.getByTestId("fast-decisions-tab-points"));

    // Missing-key notice is shown, but point opt-in remains configurable independently of key presence.
    expect(screen.getByTestId("fast-decisions-missing-key-notice")).toBeInTheDocument();

    // Turning P4 on starts in "observe" (Compare only) and writes daemon-wide `decisions.P4` object.
    const p4Row = screen.getByTestId("fast-decision-point-P4");
    await userEvent.click(within(p4Row).getByRole("switch"));
    await waitFor(() => expect(within(p4Row).getByRole("switch")).toHaveAttribute("aria-checked", "true"));

    expect(transport.calls).toContainEqual({
      op: "config_set_local",
      payload: {
        op: "config_set_local",
        path: "decisions.P4",
        value: { mode: "observe", thresholds: { noul_certainty: 0.8 }, deadline_ms: 1500, retry_budget: 1 },
      },
    });

    // Neighbor P5 stayed off.
    expect(within(screen.getByTestId("fast-decision-point-P5")).getByRole("switch")).toHaveAttribute(
      "aria-checked",
      "false",
    );

    // Uncalibrated P4 cannot select "act" ("Use when confident").
    const p4Select = screen.getByTestId("fast-decision-mode-P4") as HTMLSelectElement;
    const p4ActOption = p4Select.querySelector('option[value="act"]') as HTMLOptionElement;
    expect(p4ActOption.disabled).toBe(true);

    // P4 can move to "recommend" (Show suggestions).
    await userEvent.selectOptions(p4Select, "recommend");
    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        op: "config_set_local",
        payload: {
          op: "config_set_local",
          path: "decisions.P4",
          value: { mode: "recommend", thresholds: { noul_certainty: 0.8 }, deadline_ms: 1500, retry_budget: 1 },
        },
      }),
    );

    // Calibrated P3 CAN enable "act" (Use when confident) after toggling on.
    const p3Row = screen.getByTestId("fast-decision-point-P3");
    await userEvent.click(within(p3Row).getByRole("switch"));
    await waitFor(() => expect(within(p3Row).getByRole("switch")).toHaveAttribute("aria-checked", "true"));

    const p3Select = screen.getByTestId("fast-decision-mode-P3") as HTMLSelectElement;
    const p3ActOption = p3Select.querySelector('option[value="act"]') as HTMLOptionElement;
    expect(p3ActOption.disabled).toBe(false);
    await userEvent.selectOptions(p3Select, "act");
    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        op: "config_set_local",
        payload: {
          op: "config_set_local",
          path: "decisions.P3",
          value: {
            mode: "act",
            thresholds: { small: 0.85, large: 0.85 },
            deadline_ms: 1500,
            retry_budget: 1,
          },
        },
      }),
    );

    // Configure an explicit P3 role model pair and verify it persists inside `decisions.P3`.
    await userEvent.click(screen.getByTestId("fast-decision-p3-pairs-toggle"));
    await userEvent.type(screen.getByTestId("fast-decision-p3-small-input"), "claude-haiku-4-5");
    await userEvent.type(screen.getByTestId("fast-decision-p3-large-input"), "claude-sonnet-4-5");
    await userEvent.click(screen.getByTestId("fast-decision-p3-pair-save"));
    await waitFor(() =>
      expect(screen.getByTestId("fast-decision-p3-pair-implementer")).toHaveTextContent(
        "claude-haiku-4-5 / claude-sonnet-4-5",
      ),
    );
    expect(transport.calls).toContainEqual({
      op: "config_set_local",
      payload: {
        op: "config_set_local",
        path: "decisions.P3",
        value: {
          mode: "act",
          thresholds: { small: 0.85, large: 0.85 },
          deadline_ms: 1500,
          retry_budget: 1,
          role_models: {
            implementer: { small: "claude-haiku-4-5", large: "claude-sonnet-4-5" },
          },
        },
      },
    });
  });

  it("handles legacy settings with missing decisions section safely (all points off, consent false)", () => {
    const parsed = extractFastDecisionSettings({ value: { agents: { messaging: { enabled: true } } } });
    expect(parsed.consent).toBe(false);
    expect(parsed.actEnabled).toBe(false);
    for (const id of DECISION_POINT_IDS) {
      expect(parsed.points[id]).toEqual({
        mode: "off",
        thresholds: {},
        deadline_ms: 1500,
        retry_budget: 1,
        role_models: {},
      });
    }
  });

  it("gates 'Let fast decisions act (experimental)' off by default and enables it only with consent and a saved key", async () => {
    render(FastDecisionsPanel);

    const card = await screen.findByTestId("fast-decisions-act-card");
    expect(card).toHaveTextContent("Let fast decisions act (experimental)");
    const toggle = within(card).getByRole("switch");
    expect(toggle).toHaveAttribute("aria-checked", "false");
    expect(toggle).toBeDisabled();

    // Store guard refuses enabling without consent and key.
    await expect(daemon.setFastDecisionActEnabled(true)).rejects.toThrow(/consent/i);

    // Accept consent without a saved key -> toggle stays disabled.
    await userEvent.click(screen.getByTestId("fast-decisions-consent-checkbox"));
    await userEvent.click(screen.getByTestId("fast-decisions-consent-accept"));
    await waitFor(() =>
      expect(screen.getByTestId("fast-decisions-consent-pill")).toHaveTextContent("Consent accepted"),
    );
    expect(within(card).getByRole("switch")).toBeDisabled();
    await expect(daemon.setFastDecisionActEnabled(true)).rejects.toThrow(/key/i);

    // Save a fake key -> now both consent and key are present, so the toggle enables.
    const input = (await screen.findByTestId("fast-decisions-key-input")) as HTMLInputElement;
    await userEvent.type(input, "ts_test_fake_key_9942");
    await userEvent.click(screen.getByTestId("fast-decisions-key-save"));
    await waitFor(() => expect(within(card).getByRole("switch")).toBeEnabled());

    // Turn on -> writes decisions.act_enabled = true.
    await userEvent.click(within(card).getByRole("switch"));
    await waitFor(() => expect(within(card).getByRole("switch")).toHaveAttribute("aria-checked", "true"));
    expect(transport.calls).toContainEqual({
      op: "config_set_local",
      payload: { op: "config_set_local", path: "decisions.act_enabled", value: true },
    });

    // Turn off -> writes decisions.act_enabled = false.
    await userEvent.click(within(card).getByRole("switch"));
    await waitFor(() => expect(within(card).getByRole("switch")).toHaveAttribute("aria-checked", "false"));
    expect(transport.calls).toContainEqual({
      op: "config_set_local",
      payload: { op: "config_set_local", path: "decisions.act_enabled", value: false },
    });
  });
});

describe("D12-8: Plain-English decision explanations", () => {
  let transport: DecisionsTestTransport;

  beforeEach(async () => {
    i18n.setExperimental([]);
    transport = new DecisionsTestTransport([]);
    daemon.stop();
    await daemon.start(transport);
    daemon.state.decisionEvaluations = [];
  });

  afterEach(() => {
    cleanup();
    daemon.stop();
    i18n.setExperimental([]);
  });

  it("renders pending/empty, applied, shadow, recommendation, blocked P4, and fallback explanations truthfully", async () => {
    render(FastDecisionsPanel);
    await userEvent.click(screen.getByTestId("fast-decisions-tab-recent"));

    // 1. Pending / no-data state.
    expect(screen.getByTestId("fast-decisions-recent-empty")).toHaveTextContent(
      "No fast decisions recorded yet.",
    );

    // 2. Live projection of DECISION.EVALUATE.COMPLETED + correlated PROVIDER_FAILOVER.SELECT.SUCCEEDED (applied P3).
    transport.emitEvents([
      {
        seq: "100",
        event_id: "ev-p3-applied",
        type: "DECISION.EVALUATE.COMPLETED",
        schema_version: 1,
        recorded_at: "2026-11-30T15:00:00Z",
        correlation_id: "corr-p3-1",
        causation_id: "",
        tags: [],
        payload: {
          kind: "DECISION.EVALUATED",
          mode: "act",
          point_id: "P3",
          answers: {
            complexity: {
              type: "score",
              score: 0.4,
              confidence: 0.92,
              probabilities: { "0": 0.6, "1": 0.4 },
            },
          },
          chosen_action: "small",
          engine: "jev",
          fallback_reason: null,
          model: "jev-1.14.0",
          latency_ms: 210,
          input_tokens: 180,
          cost_usd: 0.00000756,
        },
      },
      {
        seq: "101",
        event_id: "ev-p3-select",
        type: "PROVIDER_FAILOVER.SELECT.SUCCEEDED",
        schema_version: 1,
        recorded_at: "2026-11-30T15:00:01Z",
        correlation_id: "corr-p3-1",
        causation_id: "",
        tags: [],
        payload: {
          operation_id: "corr-p3-1",
          model: "anthropic/claude-haiku-4-5",
          why_this_model: "Small change routed to Claude Haiku",
        },
      },
    ]);
    daemon.flushNow();

    // A selection is not the model that ran: the card says what was selected and that the
    // model that ran is unknown until the tool reports it.
    expect(await screen.findByTestId("fast-decision-explanation-ev-p3-applied")).toHaveTextContent(
      "Tamma judged this a small change (92%), so it selected Claude Haiku; the model that ran was not reported.",
    );
    expect(screen.getByTestId("fast-decision-badge-ev-p3-applied")).toHaveTextContent("Applied");

    // The turn's completion reports the model that ran.
    transport.emitEvents([
      {
        seq: "102",
        event_id: "ev-p3-finish",
        type: "PROVIDER_RUN.FINISH.SUCCEEDED",
        schema_version: 1,
        recorded_at: "2026-11-30T15:00:02Z",
        correlation_id: "corr-p3-1",
        causation_id: "",
        tags: [],
        payload: {
          accountId: "claude:work",
          model: "anthropic/claude-haiku-4-5",
          actualModel: "claude-haiku-4-5-20251001",
          resolvedModel: "claude-haiku-4-5-20251001",
          modelSource: "reported",
          usage: { input_tokens: 1, output_tokens: 1 },
        },
      },
    ]);
    daemon.flushNow();
    await waitFor(() =>
      expect(screen.getByTestId("fast-decision-explanation-ev-p3-applied")).toHaveTextContent(
        "Tamma judged this a small change (92%), so it used Claude Haiku.",
      ),
    );

    // 3. Shadow (observe), recommendation, blocked P4 suggestion, and fallback records.
    const extra: DecisionEvaluationRecord[] = [
      {
        id: "ev-shadow",
        at: Date.parse("2026-11-30T15:01:00Z"),
        correlationId: "corr-shadow",
        pointId: "P1",
        mode: "observe",
        answers: {
          intent: {
            type: "choice",
            choice: "propose_work",
            confidence: 0.89,
            probabilities: { propose_work: 0.89, answer: 0.11 },
          },
        },
        chosenAction: "baseline",
        engine: "jev",
        fallbackReason: null,
        model: "jev-1.14.0",
        latencyMs: 190,
        inputTokens: 120,
        costUsd: 0.000005,
      },
      {
        id: "ev-recommend",
        at: Date.parse("2026-11-30T15:02:00Z"),
        correlationId: "corr-rec",
        pointId: "P3",
        mode: "recommend",
        answers: {
          complexity: {
            type: "score",
            score: 0.5,
            confidence: 0.91,
            probabilities: { "0": 0.5, "1": 0.5 },
          },
        },
        chosenAction: "baseline",
        engine: "jev",
        fallbackReason: null,
        model: "jev-1.14.0",
        latencyMs: 220,
        inputTokens: 140,
        costUsd: 0.000006,
        outcome: { actualModel: "claude-sonnet-4-5" },
      },
      {
        id: "ev-p4-blocked",
        at: Date.parse("2026-11-30T15:03:00Z"),
        correlationId: "corr-p4",
        pointId: "P4",
        mode: "recommend",
        answers: {
          disposition: {
            type: "choice",
            choice: "run",
            confidence: 0.94,
            probabilities: { run: 0.94, ask: 0.05, refuse: 0.01 },
          },
        },
        chosenAction: "baseline",
        engine: "jev",
        fallbackReason: null,
        model: "jev-1.14.0",
        latencyMs: 175,
        inputTokens: 110,
        costUsd: 0.0000046,
        outcome: { actualAction: "ask", blockedByPolicy: true },
      },
      {
        id: "ev-fallback",
        at: Date.parse("2026-11-30T15:04:00Z"),
        correlationId: "corr-fb",
        pointId: "P2",
        mode: "act",
        answers: {},
        chosenAction: "baseline",
        engine: "rules",
        fallbackReason: "timeout",
        model: null,
        latencyMs: 1500,
        inputTokens: 0,
        costUsd: 0,
      },
    ];
    daemon.state.decisionEvaluations = [...daemon.state.decisionEvaluations, ...extra];

    expect(await screen.findByTestId("fast-decision-badge-ev-shadow")).toHaveTextContent("Compared");
    expect(screen.getByTestId("fast-decision-explanation-ev-shadow")).toHaveTextContent(
      /Compared in the background: TypeSafe Jev judged this a request to start work \(89%\)/,
    );

    expect(screen.getByTestId("fast-decision-badge-ev-recommend")).toHaveTextContent("Suggestion");
    expect(screen.getByTestId("fast-decision-explanation-ev-recommend")).toHaveTextContent(
      /Suggested a small change \(91%\), while Tamma used Claude Sonnet \(suggestion only\)\./,
    );

    expect(screen.getByTestId("fast-decision-badge-ev-p4-blocked")).toHaveTextContent("Safety rule kept");
    expect(screen.getByTestId("fast-decision-explanation-ev-p4-blocked")).toHaveTextContent(
      /TypeSafe Jev leaned toward running this tool \(94%\), but Tamma's safety rules still required your approval\./,
    );

    expect(screen.getByTestId("fast-decision-badge-ev-fallback")).toHaveTextContent("Standard rules");
    expect(screen.getByTestId("fast-decision-explanation-ev-fallback")).toHaveTextContent(
      "TypeSafe did not answer in time, so Tamma used its standard rules.",
    );

    // Pure check for oversize_state fallback wording.
    const oversize = explainDecision({
      ...extra[3]!,
      fallbackReason: "oversize_state",
    });
    expect(oversize.sentence).toContain("above the size limit");
    expect(oversize.sentence).toContain("nothing was sent");

    // Shared decision-module evaluations show a plain label (never raw `decision_module`).
    const sharedRecord: DecisionEvaluationRecord = {
      id: "ev-shared-act",
      at: Date.parse("2026-11-30T15:05:00Z"),
      correlationId: "corr-shared",
      pointId: "decision_module",
      mode: "act",
      answers: {
        escalate: {
          type: "choice",
          choice: "escalate",
          confidence: 0.91,
          probabilities: { proceed: 0.09, escalate: 0.91 },
        },
      },
      chosenAction: "escalate",
      engine: "jev",
      fallbackReason: null,
      model: "jev-1.14.0",
      latencyMs: 120,
      inputTokens: 90,
      costUsd: 0.0000038,
    };
    daemon.state.decisionEvaluations = [...daemon.state.decisionEvaluations, sharedRecord];
    const sharedCard = await screen.findByTestId("fast-decision-item-ev-shared-act");
    expect(sharedCard).toHaveTextContent("Shared decisions");
    expect(sharedCard.textContent).not.toContain("decision_module");
    expect(screen.getByTestId("fast-decision-explanation-ev-shared-act")).toHaveTextContent(
      "Tamma judged this a borderline action that warrants asking first (91%), so it asked for your approval.",
    );
  });
});
