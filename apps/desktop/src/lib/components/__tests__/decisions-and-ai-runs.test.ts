/**
 * Regression suite for:
 * 1. Decision voting/locking wired through typed Lawh host ops (`lawh_decisions` +
 *    `lawh_decision_answer`) with zero optimistic state updates and honest CAS conflicts.
 * 2. Tamma AI workflow start UI (visible only when signed in, explicit confirmation of
 *    outbound payload, confirmed run status, plain-English validation & service errors, EN + AR).
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { guidanceFor, parseLabels, runStatusKey } from "../../brain/tamma-ai";
import { i18n } from "../../i18n/i18n.svelte";
import { TransportError } from "../../ipc/transport";
import type { LawhDecision } from "../../ipc/types";
import { normalizeLawhDecision, normalizeLawhDecisionList } from "../../lawh/decisions";
import { daemon } from "../../stores/daemon.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import DecisionCard from "../lawh/DecisionCard.svelte";
import TammaAiPanel from "../prefs/TammaAiPanel.svelte";

function opsSent(spy: ReturnType<typeof vi.spyOn>): Record<string, unknown>[] {
  return spy.mock.calls.filter((c: unknown[]) => c[0] === "daemon_call").map((c: unknown[]) => (c[1] as { op: Record<string, unknown> }).op);
}

describe("Lawh decision normalizers", () => {
  it("normalizes daemon decision_view payloads defensively", () => {
    const view = normalizeLawhDecision({
      decisionId: "dc_1",
      pageId: "pg_1",
      projectId: "proj-1",
      key: "acceptance",
      status: "open",
      revision: 2,
      answerSeq: 4,
      threshold: 2,
      votes: { accept: 1, reject: 0 },
      myVote: "accept",
      wording: {
        question: "Accept Design?",
        context: "Design review",
        options: [
          { id: "accept", label: "Accept", detail: "Ship it", recommended: true },
          { id: "reject", label: "Reject", detail: "Send back", recommended: false },
        ],
      },
    });
    expect(view).toMatchObject({
      id: "dc_1",
      pageId: "pg_1",
      projectId: "proj-1",
      key: "acceptance",
      status: "pending",
      lawhStatus: "open",
      revision: 2,
      answerSeq: 4,
      quorum: 2,
      myVote: "accept",
      lockedOption: null,
    });
    expect(view?.options.map((o) => [o.id, o.votes, o.recommended])).toEqual([
      ["accept", 1, true],
      ["reject", 0, false],
    ]);
    expect(normalizeLawhDecisionList({ decisions: [{ decisionId: "dc_2", wording: { question: "Q?", options: [] } }, {}] })).toHaveLength(1);
    expect(normalizeLawhDecision(null)).toBeNull();
  });
});

describe("DecisionCard + DaemonStore wired to lawh_decision_answer", () => {
  beforeEach(async () => {
    i18n.setLocale("en");
    await daemon.start(new DemoTransport({ replyDelayMs: 0 }));
    daemon.flushNow();
  });
  afterEach(() => {
    cleanup();
    daemon.stop();
    vi.restoreAllMocks();
  });

  it("sends lawh_decision_answer with confirmed revision/expected_seq and never mutates optimistically on error", async () => {
    const single: LawhDecision = {
      id: "dc-single",
      projectId: "tamma-desktop",
      pageId: "pg-single",
      key: "acceptance",
      revision: 1,
      answerSeq: 0,
      lawhStatus: "open",
      title: "Accept Architecture Design?",
      summary: "",
      url: "",
      status: "pending",
      at: Date.now(),
      severity: "normal",
      quorum: 1,
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "reject", label: "Reject", votes: 0 },
      ],
      myVote: null,
      lockedOption: null,
    };
    daemon.state.decisions.push(single);

    const spy = vi.spyOn(daemon, "request").mockRejectedValueOnce(new TransportError("DAEMON.RPC_ERROR", "engine busy"));
    render(DecisionCard, { props: { decision: daemon.state.decisions.find((d) => d.id === "dc-single")! } });

    await userEvent.click(screen.getByRole("radio", { name: /Accept/ }));
    // Draft selection never alters daemon vote counts or lockedOption.
    expect(daemon.state.decisions.find((d) => d.id === "dc-single")?.options[0]?.votes).toBe(0);
    expect(daemon.state.decisions.find((d) => d.id === "dc-single")?.myVote).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: /Lock decision/ }));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("engine busy"));

    // Failed RPC left state untouched (no optimistic vote or lock).
    const afterFail = daemon.state.decisions.find((d) => d.id === "dc-single")!;
    expect(afterFail.myVote).toBeNull();
    expect(afterFail.lockedOption).toBeNull();
    expect(afterFail.options[0]?.votes).toBe(0);

    const sent = opsSent(spy);
    expect(sent).toEqual([
      {
        op: "lawh_decision_answer",
        decision_id: "dc-single",
        revision: 1,
        option_id: "accept",
        expected_seq: 0,
      },
    ]);
    // Never calls removed journal-only commands.
    expect(spy.mock.calls.some((c: unknown[]) => c[0] === "lawh_vote" || c[0] === "lawh_lock")).toBe(false);
  });

  it("refreshes decisions and renders an honest conflict alert on DAEMON.CONFLICT (CAS race)", async () => {
    const target = daemon.state.decisions.find((d) => d.id === "lawh-14")!;
    const spy = vi.spyOn(daemon, "request");
    spy.mockRejectedValueOnce(new TransportError("DAEMON.CONFLICT", "another answer was recorded first"));

    render(DecisionCard, { props: { decision: target } });
    await userEvent.click(screen.getByRole("radio", { name: /Allow for style-src only/ }));
    await userEvent.click(screen.getByRole("button", { name: /Lock decision/ }));

    await waitFor(() => expect(screen.getByTestId("decision-conflict")).toBeInTheDocument());
    expect(screen.getByTestId("decision-conflict")).toHaveAttribute("role", "alert");
    // Followed up with lawh_decisions to resync true state from daemon.
    expect(opsSent(spy).map((o) => o["op"])).toEqual(["lawh_decision_answer", "lawh_decisions"]);
  });
});

describe("Tamma AI workflow start UI", () => {
  beforeEach(async () => {
    i18n.setLocale("en");
    tammaAi.reset();
    await daemon.start(new DemoTransport({ replyDelayMs: 0 }));
  });
  afterEach(() => {
    cleanup();
    daemon.stop();
    tammaAi.reset();
    vi.restoreAllMocks();
  });

  it("parses labels within protocol bounds and maps extra guidance codes", () => {
    expect(parseLabels(" bug , backend, bug , ")).toEqual({ ok: true, labels: ["bug", "backend"] });
    expect(parseLabels(Array.from({ length: 17 }, (_, i) => `l${i}`).join(","))).toEqual({ ok: false, reason: "tooMany" });
    expect(parseLabels("x".repeat(65))).toEqual({ ok: false, reason: "tooLong" });
    expect(guidanceFor("BRAIN.RATE_LIMITED")).toBe("rateLimited");
    expect(guidanceFor("BRAIN.FORBIDDEN")).toBe("forbidden");
    expect(guidanceFor("DAEMON.NOT_CONNECTED")).toBe("offline");
    expect(runStatusKey("completed")).toBe("tammaAi.run.status.completed");
    expect(runStatusKey("weird")).toBe("tammaAi.run.status.unknown");
  });

  it("hides the workflow start form completely when signed out", async () => {
    render(TammaAiPanel);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-run-section")).toBeInTheDocument());

    await userEvent.click(screen.getByTestId("tamma-ai-sign-out"));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-sign-in")).toBeInTheDocument());
    expect(screen.queryByTestId("tamma-ai-run-section")).toBeNull();
    expect(screen.queryByTestId("tamma-ai-run-form")).toBeNull();
  });

  it("requires confirmation of outbound data, validates inputs, starts a run with title/summary/labels and shows real status", async () => {
    const spy = vi.spyOn(daemon, "request");
    render(TammaAiPanel);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-run-form")).toBeInTheDocument());

    // Turn on Tamma AI and register this device so the Brain accepts the run.
    await userEvent.click(screen.getByRole("radio", { name: "Tamma AI" }));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-register")).toBeInTheDocument());
    await userEvent.click(screen.getByTestId("tamma-ai-register"));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-registered")).toHaveTextContent("Yes"));

    const form = screen.getByTestId("tamma-ai-run-form");
    const submit = within(form).getByTestId("tamma-ai-run-submit");
    expect(submit).toBeDisabled();

    // Disclosure names the Brain service URL and clarifies code stays local.
    expect(within(form).getByTestId("tamma-ai-send-confirm")).toHaveTextContent("https://brain.tamma.dev");
    expect(within(form).getByTestId("tamma-ai-send-confirm")).toHaveTextContent(/source code/i);

    await userEvent.type(within(form).getByTestId("tamma-ai-title-input"), "Wire decision voting and AI runs");
    await userEvent.type(within(form).getByTestId("tamma-ai-summary-input"), "Connect Lawh RPCs and workflow start UI.");
    await userEvent.type(within(form).getByTestId("tamma-ai-labels-input"), "bug, launch");
    // Still disabled until explicit confirmation is ticked.
    expect(submit).toBeDisabled();

    await userEvent.click(within(form).getByTestId("tamma-ai-confirm-checkbox"));
    expect(submit).toBeEnabled();

    await userEvent.click(submit);

    await waitFor(() => expect(screen.getByTestId("tamma-ai-run-status")).toBeInTheDocument());
    expect(screen.getByTestId("tamma-ai-run-state")).toHaveTextContent("Completed");
    expect(screen.getByTestId("tamma-ai-run-id")).toHaveTextContent(/^run-demo-/);
    expect(screen.getByTestId("tamma-ai-run-status")).toHaveTextContent("feature.v1");

    const startOp = opsSent(spy).find((o) => o["op"] === "brain_run_start");
    expect(startOp).toEqual({
      op: "brain_run_start",
      workflow_id: "feature.v1",
      title: "Wire decision voting and AI runs",
      summary: "Connect Lawh RPCs and workflow start UI.",
      labels: ["bug", "launch"],
    });
    expect(opsSent(spy).some((o) => o["op"] === "brain_run_status")).toBe(true);
    // Confirmation resets after a successful launch.
    expect(within(form).getByTestId("tamma-ai-confirm-checkbox")).not.toBeChecked();
  });

  it("shows plain-English validation errors without calling the daemon, and plain-English service errors when Tamma AI is off", async () => {
    const spy = vi.spyOn(daemon, "request");
    render(TammaAiPanel);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-run-form")).toBeInTheDocument());

    const form = screen.getByTestId("tamma-ai-run-form");
    const wf = within(form).getByTestId("tamma-ai-workflow-input");
    await userEvent.clear(wf);
    await userEvent.type(wf, "bad workflow id");
    await userEvent.type(within(form).getByTestId("tamma-ai-title-input"), "Valid title");
    await userEvent.click(within(form).getByTestId("tamma-ai-confirm-checkbox"));
    await userEvent.click(within(form).getByTestId("tamma-ai-run-submit"));

    expect(within(form).getByTestId("tamma-ai-run-validation")).toHaveAttribute("role", "alert");
    expect(opsSent(spy).some((o) => o["op"] === "brain_run_start")).toBe(false);

    // Fix workflow ID while Tamma AI is still OFF -> daemon returns ENTITLEMENT.TAMMA_AI_REQUIRED.
    await userEvent.clear(wf);
    await userEvent.type(wf, "feature.v1");
    await userEvent.click(within(form).getByTestId("tamma-ai-run-submit"));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-guidance")).toHaveAttribute("data-code", "ENTITLEMENT.TAMMA_AI_REQUIRED"));
    expect(screen.getByTestId("tamma-ai-guidance")).toHaveTextContent("This needs Tamma AI");
  });

  it("renders the workflow start form in Arabic (RTL)", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    try {
      render(TammaAiPanel);
      await waitFor(() => expect(screen.getByTestId("tamma-ai-run-section")).toBeInTheDocument());
      expect(screen.getByRole("heading", { name: "بدء مسار عمل Tamma AI" })).toBeInTheDocument();
      expect(screen.getByTestId("tamma-ai-workflow-input")).toHaveAttribute("dir", "ltr");
      expect(document.documentElement.dir).toBe("rtl");
    } finally {
      i18n.setExperimental([]);
      i18n.setLocale("en");
    }
  });
});
