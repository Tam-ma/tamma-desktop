/**
 * Regression suite for:
 * 1. Decision voting/locking wired through typed Lawh host ops (`lawh_decisions` +
 *    `lawh_decision_answer`) with zero optimistic state updates and honest CAS conflicts.
 * 2. Tamma AI connection settings and one-time consent in the main composer.
 */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { guidanceFor, parseLabels, runStatusKey } from "../../brain/tamma-ai";
import { i18n } from "../../i18n/i18n.svelte";
import { TransportError } from "../../ipc/transport";
import type { LawhDecision } from "../../ipc/types";
import { normalizeLawhDecision, normalizeLawhDecisionList } from "../../lawh/decisions";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import Composer from "../canvas/Composer.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";
import TammaAiPanel from "../prefs/TammaAiPanel.svelte";
import QuitDialog from "../shell/QuitDialog.svelte";

const notDoneDecision: LawhDecision = {
  id: "task-not-done",
  projectId: "tamma-desktop",
  title: "Not done: ask_completed",
  summary: "",
  url: "",
  status: "pending",
  at: 0,
  severity: "normal",
  options: [{ id: "request_revision", label: "Check again", votes: 0 }],
  myVote: null,
  lockedOption: null,
  notDone: true,
};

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
    ui.quitCount = null;
    daemon.stop();
    vi.restoreAllMocks();
  });

  it("closes More actions with Escape even when focus is outside the menu", async () => {
    const user = userEvent.setup();
    render(DecisionCard, { props: { decision: notDoneDecision } });
    const more = screen.getByRole("button", { name: /More actions for Not done: ask_completed/ });
    const checkAgain = screen.getByRole("button", { name: "Check again" });
    await user.click(more);
    expect(await screen.findByRole("menu", { hidden: true })).toHaveAttribute("data-state", "open");
    expect(more).toHaveAttribute("aria-expanded", "true");

    checkAgain.focus();
    expect(checkAgain).toHaveFocus();
    await fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("menu", { hidden: true })).not.toBeInTheDocument());
    expect(more).toHaveAttribute("aria-expanded", "false");
    await user.click(checkAgain);
    expect(screen.getByRole("textbox", { name: "Optional note before checking again" })).toBeEnabled();
  });

  it("lets Escape dismiss the quit dialog while More actions is open", async () => {
    const user = userEvent.setup();
    vi.spyOn(daemon, "request").mockResolvedValue(undefined);
    render(DecisionCard, { props: { decision: notDoneDecision } });
    const more = screen.getByRole("button", { name: /More actions for Not done: ask_completed/ });
    await user.click(more);
    expect(more).toHaveAttribute("aria-expanded", "true");

    ui.quitCount = 1;
    render(QuitDialog);
    const dialog = await screen.findByRole("alertdialog");
    await fireEvent.keyDown(window, { key: "Escape" });
    expect(more).toHaveAttribute("aria-expanded", "true");
    await fireEvent.keyDown(dialog, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument());
    expect(daemon.request).toHaveBeenCalledWith("quit_ui", { choice: "cancel" });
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

    await userEvent.click(screen.getByRole("button", { name: /^Accept$/ }));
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
    expect(guidanceFor("BRAIN.RESTRICTIONS_UNENFORCED")).toBe("providerRestrictions");
    expect(guidanceFor("BRAIN.NO_WORKSPACE")).toBe("noWorkspace");
    expect(guidanceFor("DAEMON.NOT_CONNECTED")).toBe("offline");
    expect(runStatusKey("completed")).toBe("tammaAi.run.status.completed");
    expect(runStatusKey("weird")).toBe("tammaAi.run.status.unknown");
  });

  it("preserves the request and waits for consent once before sending from the composer", async () => {
    await tammaAi.setEnabled(true);
    // The CLI has enabled cloud planning after the desktop cached a local status.
    tammaAi.status = { ...tammaAi.status!, enabled: false };
    const send = vi.spyOn(daemon, "sendOrc").mockResolvedValue(null);
    render(Composer);
    const box = screen.getByRole("textbox");
    await userEvent.type(box, "Fix the counter");
    await userEvent.click(screen.getByRole("button", {name: "Send"}));
    expect(await screen.findByText(i18n.t("tammaAi.sent.intro"))).toBeVisible();
    expect(send).not.toHaveBeenCalled();
    expect(box).toHaveValue("Fix the counter");
    await userEvent.click(screen.getByRole("button", {name: "Accept and send"}));
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    tammaAi.reset();
    await userEvent.type(box, "Try another fix");
    await userEvent.click(screen.getByRole("button", {name: "Send"}));
    await waitFor(() => expect(send).toHaveBeenCalledTimes(2));
  });

  it("dismisses an outstanding notice when planning switches back to this computer", async () => {
    await tammaAi.setEnabled(true);
    const send = vi.spyOn(daemon, "sendOrc").mockResolvedValue(null);
    render(Composer);
    await userEvent.type(screen.getByRole("textbox"), "Fix the counter");
    await userEvent.click(screen.getByRole("button", {name: "Send"}));
    expect(await screen.findByText(i18n.t("tammaAi.sent.intro"))).toBeVisible();
    await tammaAi.setEnabled(false);
    await waitFor(() => expect(screen.queryByText(i18n.t("tammaAi.sent.intro"))).toBeNull());
    await userEvent.click(screen.getByRole("button", {name: "Send"}));
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
  });

  it("keeps signed-in Settings focused on connection and planning", async () => {
    render(TammaAiPanel);
    await screen.findByTestId("tamma-ai-sign-out");
    expect(screen.queryByTestId("tamma-ai-run-section")).toBeNull();
    expect(screen.queryByTestId("tamma-ai-run-form")).toBeNull();
  });
});
