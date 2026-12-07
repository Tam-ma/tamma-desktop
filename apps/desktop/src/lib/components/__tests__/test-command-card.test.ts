import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { LawhDecision, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import DecisionCard from "../lawh/DecisionCard.svelte";

// The card as it arrives through events: its commands stay out of them.
function published(): StoredEvent {
  return {
    seq: "1",
    event_id: "ev-1",
    type: "LAWH.DECISION.PUBLISHED",
    schema_version: 1,
    recorded_at: "2026-12-03T22:11:58.914Z",
    correlation_id: "corr-1",
    payload: {
      decisionId: "task-tc1",
      projectId: "roombook",
      title: "Which command checks work in this project?",
      summary: "Tamma checks its work by running this project's tests. Confirm the command it found, edit it, or decline: runs then end not done.",
      url: "",
      severity: "normal",
      options: [
        { id: "accept", label: "Confirm", votes: 0, recommended: true },
        { id: "request_revision", label: "Edit", votes: 0, recommended: false },
        { id: "reject", label: "Decline", votes: 0, recommended: false },
      ],
      source: "task",
      taskKind: "test_command",
      revision: 1,
      workflowId: "test-command:roombook",
      subject: { kind: "test_command" },
    },
    tags: [],
  };
}

function resetStore(): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  i18n.setExperimental([]);
  i18n.setLocale("en");
}

beforeEach(() => {
  localStorage.clear();
  resetStore();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  resetStore();
});

function arrived(): { decision: LawhDecision; effects: Effect[] } {
  const effects: Effect[] = [];
  applyStoredEvents(daemon.state, [published()], false, effects);
  return { decision: daemon.state.decisions.find((d) => d.id === "task-tc1")!, effects };
}

describe("A test command card", () => {
  it("waits for its commands without saying none were found or letting the person answer", async () => {
    const { decision, effects } = arrived();
    expect(effects).toContainEqual({ type: "tasks.refresh", workflowIds: ["test-command:roombook"] });
    const view = render(DecisionCard, { props: { decision } });
    expect(screen.getByTestId("test-command-status")).toHaveTextContent("Checking this project's files for a test command");
    expect(screen.queryByText(/found no test command/)).toBeNull();
    expect(screen.getByTestId("test-command-input")).toBeDisabled();
    expect(screen.getByTestId("test-command-confirm")).toBeDisabled();
    expect(screen.getByTestId("decision-option-reject")).toBeDisabled();

    // Loaded: the found command, ready to confirm.
    await view.rerender({ decision: { ...decision, testCommandCandidates: ["npm run test", "npm run lint"] } });
    expect(screen.getByTestId("test-command-status")).toHaveTextContent("Run this command to check work?");
    expect(screen.getByTestId("test-command-input")).toHaveValue("npm run test");
    expect(screen.getByTestId("test-command-input")).toBeEnabled();
    expect(screen.getByTestId("test-command-confirm")).toBeEnabled();
    expect(screen.getByTestId("decision-option-reject")).toBeEnabled();

    // None found: said only once the files were read.
    await view.rerender({ decision: { ...decision, testCommandCandidates: [] } });
    expect(screen.getByTestId("test-command-status")).toHaveTextContent("Tamma found no test command in this project's files.");
    expect(screen.getByTestId("test-command-input")).toBeEnabled();
    expect(screen.getByTestId("decision-option-reject")).toBeEnabled();
  });

  it("says so when its commands could not be loaded, and lets the person try again or type one", async () => {
    const { decision } = arrived();
    const retry = vi.spyOn(daemon, "loadTestCommandCandidates").mockResolvedValue();
    render(DecisionCard, { props: { decision: { ...decision, testCommandLoadFailed: true } } });
    expect(screen.getByTestId("test-command-status")).toHaveTextContent("couldn't load the test command it found");
    expect(screen.queryByText(/found no test command/)).toBeNull();
    expect(screen.getByTestId("test-command-input")).toBeEnabled();
    expect(screen.getByTestId("decision-option-reject")).toBeEnabled();
    await fireEvent.click(screen.getByTestId("test-command-retry"));
    expect(retry).toHaveBeenCalledWith("test-command:roombook");
  });

  it("without its workflow, asks the person to type a command and offers no Try again", () => {
    const { decision } = arrived();
    const { workflowId: _dropped, ...withoutWorkflow } = decision;
    render(DecisionCard, { props: { decision: withoutWorkflow } });
    expect(screen.getByTestId("test-command-status")).toHaveTextContent("Type the command that runs its tests, or decline.");
    expect(screen.getByTestId("test-command-status")).not.toHaveTextContent("Try again");
    expect(screen.queryByTestId("test-command-retry")).toBeNull();
    expect(screen.getByTestId("test-command-input")).toBeEnabled();
  });

  it("sends nothing when Enter is pressed while it loads", async () => {
    const { decision } = arrived();
    const answer = vi.spyOn(daemon, "answerDecision");
    expect(decision.testCommandCandidates).toBeUndefined();
    render(DecisionCard, { props: { decision } });
    await fireEvent.submit(screen.getByTestId("test-command-form"));
    expect(answer).not.toHaveBeenCalled();
  });

  it("keeps what the person typed when the found commands arrive later", async () => {
    const { decision } = arrived();
    const view = render(DecisionCard, { props: { decision: { ...decision, testCommandLoadFailed: true } } });
    await fireEvent.input(screen.getByTestId("test-command-input"), { target: { value: "node --test" } });
    await view.rerender({ decision: { ...decision, testCommandCandidates: ["npm run test", "npm run lint"] } });
    expect(screen.getByTestId("test-command-input")).toHaveValue("node --test");
  });

  // v0.1.42 benchmark: the person confirmed `npm run test` and the run showed "Lint passes: Not
  // configured", because the card never asked about the project's lint command.
  it("offers the project's lint command and sends it with the test command", async () => {
    const { decision } = arrived();
    const answer = vi.spyOn(daemon, "answerDecision").mockResolvedValue({ state: "committed", settled: true });
    render(DecisionCard, {
      props: { decision: { ...decision, testCommandCandidates: ["npm run test"], lintCommandCandidates: ["npm run lint"] } },
    });
    expect(screen.getByTestId("test-command-lint-input")).toHaveValue("npm run lint");
    await fireEvent.click(screen.getByTestId("test-command-confirm"));
    expect(answer).toHaveBeenCalledWith("task-tc1", "accept", { notes: "npm run test", lintCommand: "npm run lint" });
  });

  it("declines the lint command when the person clears it, and offers none when none was found", async () => {
    const { decision } = arrived();
    const answer = vi.spyOn(daemon, "answerDecision").mockResolvedValue({ state: "committed", settled: true });
    const view = render(DecisionCard, {
      props: { decision: { ...decision, testCommandCandidates: ["npm run test"], lintCommandCandidates: ["npm run lint"] } },
    });
    await fireEvent.input(screen.getByTestId("test-command-lint-input"), { target: { value: "  " } });
    await fireEvent.click(screen.getByTestId("test-command-confirm"));
    expect(answer).toHaveBeenCalledWith("task-tc1", "accept", { notes: "npm run test", lintCommand: "" });
    await view.rerender({ decision: { ...decision, testCommandCandidates: ["npm run test"], lintCommandCandidates: [] } });
    expect(screen.queryByTestId("test-command-lint-input")).toBeNull();
  });

  // The v0.1.42 project had confirmed its test command already: the card comes back for lint only.
  it("asks for the lint command alone once the test command is confirmed", async () => {
    const { decision } = arrived();
    const answer = vi.spyOn(daemon, "answerDecision").mockResolvedValue({ state: "committed", settled: true });
    render(DecisionCard, {
      props: { decision: { ...decision, lintOnly: true, testCommandCandidates: [], lintCommandCandidates: ["npm run lint"] } },
    });
    expect(screen.queryByTestId("test-command-input")).toBeNull();
    expect(screen.getByText(i18n.t("decision.testCommandLintOnlyAsk"))).toBeInTheDocument();
    await fireEvent.input(screen.getByTestId("test-command-lint-input"), { target: { value: "npm run lint -- --fix" } });
    await fireEvent.click(screen.getByTestId("test-command-confirm"));
    expect(answer).toHaveBeenCalledWith("task-tc1", "accept", { lintCommand: "npm run lint -- --fix" });
  });

  it("names the lint field when the lint command is refused, in Arabic too", async () => {
    for (const [locale, text] of [
      ["en", "The lint command isn't one Tamma can run."],
      ["ar", "أمر التدقيق ليس أمرًا يستطيع Tamma تشغيله."],
    ] as const) {
      i18n.setExperimental(locale === "ar" ? ["arabic"] : []);
      i18n.setLocale(locale);
      const { decision } = arrived();
      vi.spyOn(daemon, "answerDecision").mockResolvedValue({
        state: "denied",
        code: "TEST_COMMAND.LINT_INVALID",
        reason: "Send the command that checks work in this project.",
      });
      const view = render(DecisionCard, {
        props: { decision: { ...decision, testCommandCandidates: ["npm run test"], lintCommandCandidates: ["npm 'run"] } },
      });
      await fireEvent.click(screen.getByTestId("test-command-confirm"));
      expect(await screen.findByTestId("decision-error")).toHaveTextContent(text);
      view.unmount();
      vi.restoreAllMocks();
    }
  });

  it("shows the loading text in Arabic too", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    const { decision } = arrived();
    render(DecisionCard, { props: { decision } });
    expect(screen.getByTestId("test-command-status")).toHaveTextContent("يبحث Tamma في ملفات هذا المشروع عن أمر اختبار");
  });
});
