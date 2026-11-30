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
  FAST_DECISIONS_CONSENT_TEXT,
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
  keychainError: string | null = null;
  resolveOverride: Record<string, unknown> | null = null;
  private persistedLocal = new Map<string, unknown>();
  private keyPresent = false;
  private generation = 1;

  constructor(private readonly experimental: string[] = ["jev"]) {
    this.inner = new DemoTransport({ replyDelayMs: 0, experimental });
  }

  seedLocal(path: string, value: unknown): void {
    this.persistedLocal.set(path, value);
  }

  seedKey(present: boolean): void {
    this.keyPresent = present;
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
    if (command === "daemon_call") {
      const op = (args as CommandArgs<"daemon_call">).op;
      this.calls.push({ op: op.op, payload: { ...(op as Record<string, unknown>) } });

      if (op.op === "decision_key_check") {
        if (this.keychainError) throw new Error(this.keychainError);
        return { present: this.keyPresent } as CommandResult<K>;
      }
      if (op.op === "decision_key_set") {
        if (this.keychainError) throw new Error(this.keychainError);
        this.keyPresent = true;
        return { present: true } as CommandResult<K>;
      }
      if (op.op === "decision_key_clear") {
        if (this.keychainError) throw new Error(this.keychainError);
        this.keyPresent = false;
        return { present: false } as CommandResult<K>;
      }
      if (op.op === "config_resolve") {
        if (this.resolveOverride) {
          return this.resolveOverride as CommandResult<K>;
        }
        const defaultPoint = () => ({ mode: "off", thresholds: {}, deadline_ms: 1500, retry_budget: 1 });
        const decisions: Record<string, unknown> = {
          consent: this.persistedLocal.get("decisions.consent") ?? false,
        };
        for (const id of ["P1", "P2", "P3", "P4", "P5", "P6", "P7"]) {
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

describe("D12-8: Fast decisions flag gating (hidden by default)", () => {
  beforeEach(() => {
    localStorage.clear();
    i18n.setExperimental([]);
    ui.load();
    ui.zen = false;
    ui.view = "orc";
    ui.setSettingsSection("providers");
  });

  afterEach(() => {
    cleanup();
    daemon.stop();
    i18n.setExperimental([]);
  });

  it("hides Fast decisions from catalog, search, navigation, and saved route resolution unless jev is enabled", async () => {
    // Pure map checks without the flag (and with unrelated flags like arabic).
    for (const flags of [[], ["arabic"]] as const) {
      const advanced = settingsSections(flags).find((s) => s.id === "advanced")!;
      expect(advanced.pages.some((p) => p.id === "fast-decisions")).toBe(false);
      expect(searchSettings("Fast decisions", flags)).toEqual([]);
      expect(searchSettings("TypeSafe", flags)).toEqual([]);
      expect(searchSettings("jev", flags)).toEqual([]);
      expect(resolveSettingsTarget("advanced", "fast-decisions", flags)).toEqual({
        section: "advanced",
        page: "presets",
      });
    }

    // Rendered Settings shell without the flag.
    const transport = new DecisionsTestTransport([]);
    render(App, { props: { transport } });
    await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());

    ui.showSettings("advanced", "fast-decisions");
    const hub = await screen.findByTestId("settings-hub");
    expect(screen.getByTestId("settings-content")).toHaveAttribute("data-page", "presets");
    expect(within(hub).queryByTestId("settings-page-advanced-fast-decisions")).toBeNull();
    expect(screen.queryByTestId("fast-decisions-panel")).toBeNull();

    // Even a forced stale/saved page id cannot mount the panel without the flag.
    ui.settingsSection = "advanced";
    ui.settingsPage = "fast-decisions";
    await waitFor(() => expect(screen.getByTestId("settings-content")).toHaveAttribute("data-page", "presets"));
    expect(screen.queryByTestId("fast-decisions-panel")).toBeNull();

    // Search inside Settings cannot find it either.
    const search = within(hub).getByTestId("settings-search");
    await userEvent.type(search, "TypeSafe");
    expect(within(hub).getByText("No matching settings.")).toBeInTheDocument();
  });

  it("reveals Settings → Advanced → Fast decisions (TypeSafe Jev) when host reports jev", async () => {
    const transport = new DecisionsTestTransport(["jev"]);
    render(App, { props: { transport } });
    await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
    await waitFor(() => expect(i18n.jevEnabled).toBe(true));

    expect(searchSettings("Fast decisions", i18n.experimental)).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          section: "advanced",
          page: "fast-decisions",
          pageLabel: "Fast decisions (TypeSafe Jev)",
        }),
      ]),
    );

    ui.showSettings("advanced", "fast-decisions");
    const hub = await screen.findByTestId("settings-hub");
    expect(within(hub).getByTestId("settings-page-advanced-fast-decisions")).toHaveTextContent(
      "Fast decisions (TypeSafe Jev)",
    );
    expect(await screen.findByTestId("fast-decisions-panel")).toBeInTheDocument();
    expect(screen.getByTestId("settings-page-title")).toHaveTextContent("Fast decisions (TypeSafe Jev)");
  });
});

describe("D12-8: Consent gating, masked keychain entry, and per-point toggles", () => {
  let transport: DecisionsTestTransport;

  beforeEach(async () => {
    i18n.setExperimental(["jev"]);
    transport = new DecisionsTestTransport(["jev"]);
    daemon.stop();
    await daemon.start(transport);
    daemon.state.fastDecisions = defaultFastDecisionSettings();
    daemon.state.fastDecisionKeyPresent = null;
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

    // Exact epic §7 consent text is shown before acceptance.
    expect(await screen.findByTestId("fast-decisions-consent-text")).toHaveTextContent(
      FAST_DECISIONS_CONSENT_TEXT,
    );
    const acceptBtn = screen.getByTestId("fast-decisions-consent-accept");
    expect(acceptBtn).toBeDisabled();

    // Points tab disables all 7 switches while consent is false.
    await userEvent.click(screen.getByTestId("fast-decisions-tab-points"));
    expect(screen.getByTestId("fast-decisions-consent-gate-notice")).toBeInTheDocument();
    for (const id of ["P1", "P2", "P3", "P4", "P5", "P6", "P7"]) {
      const row = screen.getByTestId(`fast-decision-point-${id}`);
      expect(within(row).getByRole("switch")).toBeDisabled();
      expect(screen.getByTestId(`fast-decision-mode-${id}`)).toBeDisabled();
    }

    // Store-level guard also refuses writing a non-off point before consent.
    await expect(
      daemon.setFastDecisionPoint("P1", {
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

  it("masks and clears the TypeSafe key, never echoes it, handles remove and vault errors", async () => {
    const secret = "fixture-not-a-real-key-two";
    const { container, unmount } = render(FastDecisionsPanel);

    const input = (await screen.findByTestId("fast-decisions-key-input")) as HTMLInputElement;
    expect(input.type).toBe("password");
    expect(input.getAttribute("autocomplete")).toBe("off");

    await userEvent.type(input, secret);
    await userEvent.click(screen.getByTestId("fast-decisions-key-save"));

    await waitFor(() => expect(screen.getByTestId("fast-decisions-key-pill")).toHaveTextContent("Key saved"));
    // Cleared immediately on success and never displayed back anywhere.
    expect(input.value).toBe("");
    expect(container.textContent).not.toContain(secret);
    expect(JSON.stringify(daemon.state)).not.toContain(secret);

    expect(transport.calls).toContainEqual({
      op: "decision_key_set",
      payload: { op: "decision_key_set", key: secret },
    });

    // Removing the key calls decision_key_clear.
    await userEvent.click(screen.getByTestId("fast-decisions-key-clear"));
    await waitFor(() => expect(screen.getByTestId("fast-decisions-key-pill")).toHaveTextContent("No key"));
    expect(transport.calls.some((c) => c.op === "decision_key_clear")).toBe(true);

    // Denied keychain error never echoes the typed key.
    transport.keychainError = `OS credential store unavailable while saving ${secret}`;
    await userEvent.type(input, secret);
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

  it("toggles individual points without touching neighbors, gates act on calibrated thresholds, and saves P3 model pairs", async () => {
    transport.seedLocal("decisions.consent", true);
    transport.seedLocal("decisions.P1", {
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

    // Turning P1 on starts in "observe" (Compare only) and writes daemon-wide `decisions.P1` object.
    const p1Row = screen.getByTestId("fast-decision-point-P1");
    await userEvent.click(within(p1Row).getByRole("switch"));
    await waitFor(() => expect(within(p1Row).getByRole("switch")).toHaveAttribute("aria-checked", "true"));

    expect(transport.calls).toContainEqual({
      op: "config_set_local",
      payload: {
        op: "config_set_local",
        path: "decisions.P1",
        value: { mode: "observe", thresholds: { noul_certainty: 0.8 }, deadline_ms: 1500, retry_budget: 1 },
      },
    });

    // Neighbor P2 stayed off.
    expect(within(screen.getByTestId("fast-decision-point-P2")).getByRole("switch")).toHaveAttribute(
      "aria-checked",
      "false",
    );

    // Uncalibrated P1 cannot select "act" ("Use when confident").
    const p1Select = screen.getByTestId("fast-decision-mode-P1") as HTMLSelectElement;
    const p1ActOption = p1Select.querySelector('option[value="act"]') as HTMLOptionElement;
    expect(p1ActOption.disabled).toBe(true);

    // P1 can move to "recommend" (Show suggestions).
    await userEvent.selectOptions(p1Select, "recommend");
    await waitFor(() =>
      expect(transport.calls).toContainEqual({
        op: "config_set_local",
        payload: {
          op: "config_set_local",
          path: "decisions.P1",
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
    for (const id of ["P1", "P2", "P3", "P4", "P5", "P6", "P7"] as const) {
      expect(parsed.points[id]).toEqual({
        mode: "off",
        thresholds: {},
        deadline_ms: 1500,
        retry_budget: 1,
        role_models: {},
      });
    }
  });
});

describe("D12-8: Plain-English decision explanations", () => {
  let transport: DecisionsTestTransport;

  beforeEach(async () => {
    i18n.setExperimental(["jev"]);
    transport = new DecisionsTestTransport(["jev"]);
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

    expect(await screen.findByTestId("fast-decision-explanation-ev-p3-applied")).toHaveTextContent(
      "Tamma judged this a small change (92%), so it used Claude Haiku.",
    );
    expect(screen.getByTestId("fast-decision-badge-ev-p3-applied")).toHaveTextContent("Applied");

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
  });
});
