/**
 * Behavioral regression suite for the "Tam, it's Done." golden stamp UI,
 * WORKFLOW.COMPLETION.CHECKED event projection, dock/Tamma AI completion
 * treatment, and status/account-switch wording cleanup.
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import type { AgentMessageSentItem, AgentWaitItem, Project, ProviderAccount, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents, PROJECTED_TYPES } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import AgentMessageRow from "../canvas/AgentMessageRow.svelte";
import OrcThread from "../canvas/OrcThread.svelte";
import SubThreadDock from "../dock/SubThreadDock.svelte";
import SubThreadView from "../dock/SubThreadView.svelte";
import StatusBar from "../status/StatusBar.svelte";
import ProvidersDashboard from "../views/ProvidersDashboard.svelte";

let seqNo = 0;
function storedEv(type: string, payload: Record<string, unknown>, tags: { key: string; value: string }[] = []): StoredEvent {
  seqNo += 1;
  return {
    seq: String(seqNo),
    event_id: `ev-stamp-${seqNo}`,
    type,
    schema_version: 1,
    recorded_at: "2026-11-30T15:00:00Z",
    correlation_id: `corr-${seqNo}`,
    payload,
    tags,
  };
}

function makeProject(id = "shop", name = "shop-utils"): Project {
  return {
    id,
    name,
    scratch: false,
    branch: "main",
    pr: null,
    status: "running",
    currentTask: "Fix pageCount",
    activeSubThreads: 0,
    pendingDecisions: 0,
    completed: false,
  };
}

function makeAccount(id: string, provider: string, account: string, subscriptionCompany?: string): ProviderAccount {
  return {
    id,
    provider,
    account,
    plan: "Max",
    status: "standby",
    ...(subscriptionCompany ? { subscriptionCompany } : {}),
    live: { pct: 12, resetsAt: null, observedAt: null },
    passive: { pct: null, resetsAt: null, observedAt: null },
    planCap: null,
    models: [],
  };
}

function mockReducedMotion(reduce: boolean): void {
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: vi.fn((query: string) => ({
      matches: query.includes("prefers-reduced-motion") ? reduce : false,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  });
}

function resetAll(): void {
  seqNo = 0;
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.approvals = [];
  daemon.liveChildren = [];
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  tammaAi.reset();
  ui.setDockPanel("threads");
  ui.dockTab = null;
  i18n.setExperimental([]);
  i18n.setLocale("en");
  mockReducedMotion(false);
}

beforeEach(() => {
  localStorage.clear();
  resetAll();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  resetAll();
});

describe("Tam golden completion stamp", () => {
  it("projects WORKFLOW.COMPLETION.CHECKED and shows the stamp ONLY on all_done", async () => {
    expect(PROJECTED_TYPES).toContain("WORKFLOW.COMPLETION.CHECKED");

    daemon.state.projects = [makeProject("shop", "shop-utils")];
    daemon.state.activeProjectId = "shop";

    // No completion event yet -> no stamp.
    const noEvent = render(OrcThread);
    expect(screen.queryByTestId("tam-stamp")).toBeNull();
    noEvent.unmount();

    // all_done completion event -> stamp + summary + asked_items checklist.
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-done-1",
            verdict: "all_done",
            checks: [
              { id: "tests", ok: true, reason: "8 of 8 tests passing" },
              { id: "merge", ok: true, reason: "Merged into main" },
            ],
            asked_items: [
              { text: "fix pageCount", done: true },
              { text: "validate perPage", done: true },
              { text: "exact error message", done: true },
            ],
            summary: "Merged into main · 8 of 8 tests passing",
            next_step: null,
          },
          [{ key: "projectId", value: "shop" }],
        ),
      ],
      false,
      [],
    );

    const allDone = render(OrcThread);
    const card = screen.getByTestId("run-completion-card");
    expect(within(card).getByTestId("tam-stamp")).toBeInTheDocument();
    expect(card).toHaveTextContent("Merged into main · 8 of 8 tests passing");
    expect(card).toHaveTextContent("You asked for: fix pageCount ✓ · validate perPage ✓ · exact error message ✓");
    allDone.unmount();

    // Partly finished / invalid / failed / cancelled / stopped verdicts NEVER show the stamp.
    for (const [idx, payload] of [
      {
        workflow_id: "wf-partial",
        verdict: "all_done",
        checks: [{ id: "tests", ok: true, reason: "" }],
        asked_items: [
          { text: "fix pageCount", done: true },
          { text: "validate perPage", done: false },
        ],
        summary: "Partly finished",
        next_step: { label: "Continue", action: "continue" },
      },
      {
        workflow_id: "wf-failed",
        verdict: "failed",
        checks: [{ id: "tests", ok: false, reason: "Build failed" }],
        asked_items: [{ text: "fix pageCount", done: false }],
        summary: "Build failed",
        next_step: null,
      },
      {
        workflow_id: "wf-cancelled",
        verdict: "cancelled",
        checks: [],
        asked_items: [],
        summary: "Cancelled",
        next_step: null,
      },
      {
        workflow_id: "wf-stopped",
        verdict: "stopped",
        checks: [],
        asked_items: [],
        summary: "Stopped",
        next_step: null,
      },
    ].entries()) {
      const pid = `proj-${idx}`;
      daemon.state.projects = [makeProject(pid, pid)];
      daemon.state.activeProjectId = pid;
      applyStoredEvents(
        daemon.state,
        [storedEv("WORKFLOW.COMPLETION.CHECKED", payload, [{ key: "projectId", value: pid }])],
        false,
        [],
      );
      const view = render(OrcThread);
      expect(screen.queryByTestId("tam-stamp"), `verdict ${String(payload.verdict)}`).toBeNull();
      view.unmount();
    }

    // Whitespace-only reason on cannot_check_here is trimmed and rejected during projection so
    // it MUST block the stamp just like Rust does.
    daemon.state.projects = [makeProject("cal-blank", "roombook")];
    daemon.state.activeProjectId = "cal-blank";
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-cal-blank-reason",
            verdict: "all_done",
            checks: [{ id: "ask_completed", ok: true }],
            asked_items: [
              {
                text: "Verify an in-place refresh in a subscribed calendar",
                done: false,
                cannot_check_here: true,
                reason: "   ",
              },
            ],
            missing_items: [],
            summary: "Merged into main",
            next_step: null,
          },
          [{ key: "projectId", value: "cal-blank" }],
        ),
      ],
      false,
      [],
    );
    const blankView = render(OrcThread);
    expect(screen.queryByTestId("tam-stamp")).toBeNull();
    blankView.unmount();

    // Items marked cannot_check_here use the distinct `done_with_outside_checks` verdict (never
    // plain `all_done` / TamStamp) and render once in the structured localized section (in both
    // English and Arabic), without duplicating the item or leaking hardcoded English into Arabic.
    daemon.state.projects = [makeProject("cal", "roombook")];
    daemon.state.activeProjectId = "cal";
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-cal-done",
            verdict: "done_with_outside_checks",
            checks: [{ id: "ask_completed", ok: true }],
            asked_items: [
              { text: "Keep calendar UID", done: true },
              {
                text: "Verify an in-place refresh in a subscribed calendar",
                done: false,
                cannot_check_here: true,
                dependency: "subscribed calendar",
                limitation: "not_installed",
                reason: "Requires a real calendar app",
              },
            ],
            cannot_check_here: [
              {
                text: "Verify an in-place refresh in a subscribed calendar",
                dependency: "subscribed calendar",
                limitation: "not_installed",
                reason: "Requires a real calendar app",
              },
            ],
            missing_items: [],
            summary:
              "Merged into main · 2 of 2 checks passing — Outside checks not run here: Verify an in-place refresh in a subscribed calendar (subscribed calendar: Requires a real calendar app)",
            next_step: null,
          },
          [{ key: "projectId", value: "cal" }],
        ),
      ],
      false,
      [],
    );
    const calDone = render(OrcThread);
    const calCard = screen.getByTestId("run-completion-card");
    expect(calCard).toHaveAttribute("data-verdict", "done_with_outside_checks");
    expect(within(calCard).queryByTestId("tam-stamp")).not.toBeInTheDocument();
    expect(within(calCard).getByTestId("completion-done-outside-checks")).toHaveTextContent(
      "Done — outside checks remain",
    );
    expect(within(calCard).getByTestId("completion-asked-items")).toHaveTextContent(
      "You asked for: Keep calendar UID ✓",
    );
    expect(within(calCard).getByTestId("completion-cannot-check-here")).toHaveTextContent(
      "Can't be checked here: Verify an in-place refresh in a subscribed calendar (subscribed calendar: Requires a real calendar app)",
    );
    expect(
      (calCard.textContent ?? "").split("Verify an in-place refresh in a subscribed calendar").length - 1,
    ).toBe(1);

    // Switch to Arabic: localized heading & label, no hardcoded English "Can't be checked here" or
    // "Outside checks not run here", rendered once.
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    await waitFor(() =>
      expect(within(calCard).getByTestId("completion-done-outside-checks")).toHaveTextContent(
        "اكتمل — بقيت فحوصات خارجية",
      ),
    );
    expect(within(calCard).getByTestId("completion-cannot-check-here")).toHaveTextContent(
      "لا يمكن التحقّق منه هنا: Verify an in-place refresh in a subscribed calendar (subscribed calendar: Requires a real calendar app)",
    );
    expect(calCard.textContent ?? "").not.toContain("Can't be checked here");
    expect(calCard.textContent ?? "").not.toContain("Outside checks not run here");
    expect(
      (calCard.textContent ?? "").split("Verify an in-place refresh in a subscribed calendar").length - 1,
    ).toBe(1);
    i18n.setLocale("en");
    calDone.unmount();

    // Legacy `all_done` completion events containing outside checks also render as finished
    // (`done_with_outside_checks`), never as `not_finished` next to a merged summary.
    daemon.state.projects = [makeProject("legacy-cal", "roombook")];
    daemon.state.activeProjectId = "legacy-cal";
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-legacy-outside",
            verdict: "all_done",
            checks: [{ id: "ask_completed", ok: true }],
            asked_items: [
              { text: "Keep calendar UID", done: true },
              {
                text: "Verify in Apple Calendar",
                done: false,
                cannot_check_here: true,
                reason: "Apple Calendar is not installed here",
              },
            ],
            cannot_check_here: [
              {
                text: "Verify in Apple Calendar",
                reason: "Apple Calendar is not installed here",
              },
            ],
            missing_items: [],
            summary: "Merged into main · 2 of 2 checks passing",
            next_step: null,
          },
          [{ key: "projectId", value: "legacy-cal" }],
        ),
      ],
      false,
      [],
    );
    const legacyDone = render(OrcThread);
    const legacyCard = screen.getByTestId("run-completion-card");
    expect(legacyCard).toHaveAttribute("data-verdict", "done_with_outside_checks");
    expect(within(legacyCard).queryByTestId("completion-not-finished")).not.toBeInTheDocument();
    expect(within(legacyCard).getByTestId("completion-done-outside-checks")).toHaveTextContent(
      "Done — outside checks remain",
    );
    expect(within(legacyCard).getByTestId("completion-cannot-check-here")).toHaveTextContent(
      "Can't be checked here: Verify in Apple Calendar (Apple Calendar is not installed here)",
    );
    legacyDone.unmount();

    // Round 11 finding 3: an unfinished local item accepted as is (`ask_completed` overridden)
    // alongside an approved outside check follows Rust's `done_with_outside_checks` verdict
    // instead of rendering as `not_finished` with the accepted typo as the failure reason.
    daemon.state.projects = [makeProject("override-outside", "roombook")];
    daemon.state.activeProjectId = "override-outside";
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-override-outside",
            verdict: "done_with_outside_checks",
            checks: [{ id: "ask_completed", ok: true }],
            overridden_checks: ["ask_completed"],
            asked_items: [
              { text: "Fix the typo in preferences", done: false },
              {
                text: "Verify Slack sync",
                done: false,
                cannot_check_here: true,
                dependency: "Slack",
                limitation: "no_account_or_credentials",
                reason: "No Slack account",
              },
            ],
            cannot_check_here: [
              {
                text: "Verify Slack sync",
                dependency: "Slack",
                limitation: "no_account_or_credentials",
                reason: "No Slack account",
              },
            ],
            missing_items: ["Fix the typo in preferences"],
            summary:
              "Merged into main (accepted as is despite ask_completed) — Outside checks not run here: Verify Slack sync (Slack: No Slack account)",
            next_step: null,
          },
          [{ key: "projectId", value: "override-outside" }],
        ),
      ],
      false,
      [],
    );
    const overrideDone = render(OrcThread);
    const overrideCard = screen.getByTestId("run-completion-card");
    expect(overrideCard).toHaveAttribute("data-verdict", "done_with_outside_checks");
    expect(within(overrideCard).queryByTestId("completion-not-finished")).not.toBeInTheDocument();
    expect(within(overrideCard).getByTestId("completion-done-outside-checks")).toHaveTextContent(
      "Done — outside checks remain",
    );
    expect(within(overrideCard).getByTestId("completion-cannot-check-here")).toHaveTextContent(
      "Can't be checked here: Verify Slack sync (Slack: No Slack account)",
    );
    overrideDone.unmount();
  });

  it("uses the exact same Arabic stamp art in English and Arabic with localized label and tooltip", async () => {
    daemon.state.projects = [makeProject("shop", "shop-utils")];
    daemon.state.activeProjectId = "shop";
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-i18n",
            verdict: "all_done",
            checks: [{ id: "pr", ok: true, reason: "Pull request opened" }],
            asked_items: [{ text: "fix pageCount", done: true }],
            summary: "Pull request opened",
            next_step: null,
          },
          [{ key: "projectId", value: "shop" }],
        ),
      ],
      false,
      [],
    );

    render(OrcThread);
    const stamp = screen.getByTestId("tam-stamp");
    const img = within(stamp).getByTestId("tam-stamp-art") as HTMLImageElement;
    const enSrc = img.getAttribute("src");
    expect(enSrc).toBeTruthy();
    expect(stamp).toHaveAttribute("aria-label", "Done");

    await userEvent.hover(stamp);
    expect(screen.getByRole("tooltip")).toHaveTextContent("Done");
    await userEvent.unhover(stamp);

    // Switch to Arabic: SAME stamp art, label and tooltip switch to "تمّ".
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    await waitFor(() => expect(stamp).toHaveAttribute("aria-label", "تمّ"));
    expect(img.getAttribute("src")).toBe(enSrc);

    await userEvent.hover(stamp);
    expect(screen.getByRole("tooltip")).toHaveTextContent("تمّ");
  });

  it("shows the tooltip on both hover and keyboard focus", async () => {
    daemon.state.projects = [makeProject("shop", "shop-utils")];
    daemon.state.activeProjectId = "shop";
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-tip",
            verdict: "all_done",
            checks: [{ id: "tests", ok: true, reason: "ok" }],
            asked_items: [{ text: "fix pageCount", done: true }],
            summary: "Pull request opened",
            next_step: null,
          },
          [{ key: "projectId", value: "shop" }],
        ),
      ],
      false,
      [],
    );

    render(OrcThread);
    const stamp = screen.getByTestId("tam-stamp");
    expect(screen.queryByRole("tooltip")).toBeNull();

    // Hover opens and unhover closes.
    await userEvent.hover(stamp);
    expect(screen.getByRole("tooltip")).toHaveTextContent("Done");
    await userEvent.unhover(stamp);
    expect(screen.queryByRole("tooltip")).toBeNull();

    // Keyboard focus opens and blur closes.
    fireEvent.focus(stamp);
    expect(screen.getByRole("tooltip")).toHaveTextContent("Done");
    fireEvent.blur(stamp);
    expect(screen.queryByRole("tooltip")).toBeNull();
  });

  it("plays the stamp press animation once by default and stays static under prefers-reduced-motion", () => {
    daemon.state.projects = [makeProject("shop", "shop-utils")];
    daemon.state.activeProjectId = "shop";
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-motion",
            verdict: "all_done",
            checks: [],
            asked_items: [],
            summary: "Pull request opened",
            next_step: null,
          },
          [{ key: "projectId", value: "shop" }],
        ),
      ],
      false,
      [],
    );

    mockReducedMotion(false);
    const animated = render(OrcThread);
    expect(screen.getByTestId("tam-stamp")).toHaveAttribute("data-motion", "animate");
    animated.unmount();

    mockReducedMotion(true);
    render(OrcThread);
    expect(screen.getByTestId("tam-stamp")).toHaveAttribute("data-motion", "static");
  });

  it("shows Not finished with reason and next_step button (and no stamp) on not_finished", () => {
    daemon.state.projects = [makeProject("shop", "shop-utils")];
    daemon.state.activeProjectId = "shop";
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-unfinished",
            verdict: "not_finished",
            checks: [
              { id: "tests", ok: false, reason: "2 pagination tests are still failing" },
              { id: "review", ok: true, reason: "Approved" },
            ],
            asked_items: [
              { text: "fix pageCount", done: true },
              { text: "validate perPage", done: false },
            ],
            summary: "Tests did not pass yet",
            next_step: { label: "Re-run tests", action: "rerun_tests" },
          },
          [{ key: "projectId", value: "shop" }],
        ),
      ],
      false,
      [],
    );

    render(OrcThread);
    const card = screen.getByTestId("run-completion-card");
    expect(within(card).queryByTestId("tam-stamp")).toBeNull();
    expect(card).toHaveTextContent("Still in progress — 2 pagination tests are still failing");
    const rerunBtn = within(card).getByRole("button", { name: "Re-run tests" });
    expect(rerunBtn).toBeInTheDocument();

    // N-A: clicking "Re-run tests" calls `workflow_resume` with `force_retest: true` directly.
    const callSpy = vi.spyOn(daemon, "call").mockResolvedValue({ status: "running" });
    const sendSpy = vi.spyOn(daemon, "sendOrc").mockResolvedValue(undefined as never);
    fireEvent.click(rerunBtn);
    expect(callSpy).toHaveBeenCalledWith({
      op: "workflow_resume",
      workflow_id: "wf-unfinished",
      force_retest: true,
      wait: false,
    });
    expect(sendSpy).not.toHaveBeenCalled();
    callSpy.mockRestore();
    sendSpy.mockRestore();
  });

  it("shows ready_to_merge with the message, a copyable git command, and Check again", async () => {
    daemon.state.projects = [makeProject("shop", "shop-utils")];
    daemon.state.activeProjectId = "shop";
    const message = "Your work is on branch tamma/wf-ready. Merge it into main when ready: git merge tamma/wf-ready";
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-ready",
            verdict: "ready_to_merge",
            checks: [
              { id: "end_state", ok: true },
              { id: "landed", ok: false, reason: message },
            ],
            asked_items: [],
            summary: message,
            next_step: { label: "Merge tamma/wf-ready", action: "merge_branch", command: "git merge tamma/wf-ready" },
            ready_to_merge: { branch: "tamma/wf-ready", base: "main", command: "git merge tamma/wf-ready", message },
          },
          [{ key: "projectId", value: "shop" }],
        ),
      ],
      false,
      [],
    );
    expect(daemon.state.completions["wf-ready"]?.verdict).toBe("ready_to_merge");
    expect(daemon.state.completions["wf-ready"]?.readyToMerge?.command).toBe("git merge tamma/wf-ready");

    render(OrcThread);
    const card = screen.getByTestId("run-completion-card");
    expect(card).toHaveAttribute("data-verdict", "ready_to_merge");
    expect(within(card).queryByTestId("tam-stamp")).toBeNull();
    expect(within(card).queryByTestId("completion-not-finished")).toBeNull();
    expect(card).toHaveTextContent("Ready to merge");
    expect(within(card).getByTestId("ready-to-merge-message")).toHaveTextContent(message);
    expect(within(card).getByTestId("ready-to-merge-command")).toHaveTextContent("git merge tamma/wf-ready");

    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    fireEvent.click(within(card).getByTestId("ready-to-merge-copy"));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("git merge tamma/wf-ready"));
    await waitFor(() => expect(within(card).getByTestId("ready-to-merge-copy")).toHaveTextContent("Copied"));

    // After merging, "Check again" resumes the run so the merge counts as landed.
    const callSpy = vi.spyOn(daemon, "call").mockResolvedValue({ status: "running" });
    fireEvent.click(within(card).getByRole("button", { name: "Check again" }));
    expect(callSpy).toHaveBeenCalledWith({ op: "workflow_resume", workflow_id: "wf-ready", wait: false });
    callSpy.mockRestore();
  });

  it("blocks the stamp for each failing precondition and shows its reason and next-step button", () => {
    const cases = [
      {
        id: "end_state",
        reason: "A stage was skipped or still has active work.",
        nextStep: { label: "Continue", action: "continue" },
      },
      {
        id: "tasks",
        reason: "One or more plan tasks are unfinished.",
        nextStep: { label: "Continue", action: "continue" },
      },
      {
        id: "review",
        reason: "1 review comment still needs a response.",
        nextStep: { label: "Address 1 review comment", action: "address_review" },
      },
      {
        id: "tests_on_base",
        reason: "A verification command failed on main.",
        nextStep: { label: "Re-run tests", action: "rerun_tests" },
      },
      {
        id: "landed",
        reason: "The requested change has no verified landing receipt.",
        nextStep: { label: "Continue", action: "continue" },
      },
      {
        id: "nothing_waiting",
        reason: "A user decision is still pending.",
        nextStep: { label: "Answer decision", action: "answer_decision" },
      },
    ] as const;

    const allIds = ["end_state", "tasks", "review", "tests_on_base", "landed", "nothing_waiting", "ask_completed"];
    for (const [idx, c] of cases.entries()) {
      const pid = `precond-${idx}`;
      daemon.state.projects = [makeProject(pid, pid)];
      daemon.state.activeProjectId = pid;
      applyStoredEvents(
        daemon.state,
        [
          storedEv(
            "WORKFLOW.COMPLETION.CHECKED",
            {
              workflow_id: `wf-${c.id}`,
              verdict: "not_finished",
              checks: allIds.map((id) => ({
                id,
                ok: id !== c.id,
                ...(id === c.id ? { reason: c.reason } : {}),
              })),
              asked_items: [{ text: "fix pageCount", done: true }],
              missing_items: [],
              summary: c.reason,
              next_step: c.nextStep,
            },
            [{ key: "projectId", value: pid }],
          ),
        ],
        false,
        [],
      );

      const view = render(OrcThread);
      const card = screen.getByTestId("run-completion-card");
      expect(within(card).queryByTestId("tam-stamp"), c.id).toBeNull();
      expect(card, c.id).toHaveTextContent(`Still in progress — ${c.reason}`);
      expect(within(card).getByRole("button", { name: c.nextStep.label }), c.id).toBeInTheDocument();
      view.unmount();
    }
  });

  it("gives no stamp and lists missing items when every precondition passes but the ask is partially delivered", () => {
    daemon.state.projects = [makeProject("shop", "shop-utils")];
    daemon.state.activeProjectId = "shop";
    applyStoredEvents(
      daemon.state,
      [
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-partial-ask",
            verdict: "not_finished",
            checks: [
              { id: "end_state", ok: true },
              { id: "tasks", ok: true },
              { id: "review", ok: true },
              { id: "tests_on_base", ok: true },
              { id: "landed", ok: true },
              { id: "nothing_waiting", ok: true },
              { id: "ask_completed", ok: false, reason: "Still requested: Keep the RangeError" },
            ],
            asked_items: [
              { text: "Fix pageCount(25,10) to return three pages", done: true },
              { text: "Keep the RangeError", done: false },
            ],
            missing_items: ["Keep the RangeError"],
            summary: "Still requested: Keep the RangeError",
            next_step: { label: "Continue", action: "continue" },
          },
          [{ key: "projectId", value: "shop" }],
        ),
      ],
      false,
      [],
    );

    render(OrcThread);
    const card = screen.getByTestId("run-completion-card");
    expect(within(card).queryByTestId("tam-stamp")).toBeNull();
    expect(card).toHaveTextContent("Still in progress — Still requested: Keep the RangeError");
    expect(card).toHaveTextContent("You asked for: Fix pageCount(25,10) to return three pages ✓ · Keep the RangeError ○");
    expect(within(card).getByRole("button", { name: "Continue" })).toBeInTheDocument();
  });

  it("gives the dock lead agent a small stamp on all_done while sub-agents keep a simple checkmark", () => {
    daemon.state.projects = [makeProject("shop", "shop-utils")];
    daemon.state.activeProjectId = "shop";
    applyStoredEvents(
      daemon.state,
      [
        storedEv("SUBTHREAD.SPAWN.RECORDED", {
          subThreadId: "wf-dock:lead",
          projectId: "shop",
          workflowId: "wf-dock",
          agent: "tamma",
          title: "Fix pageCount",
          status: "done",
          isLead: true,
        }),
        storedEv("SUBTHREAD.SPAWN.RECORDED", {
          subThreadId: "wf-dock:coder",
          projectId: "shop",
          workflowId: "wf-dock",
          parentThreadId: "wf-dock:lead",
          agent: "coder",
          title: "Edit pagination.ts",
          status: "done",
        }),
        storedEv(
          "WORKFLOW.COMPLETION.CHECKED",
          {
            workflow_id: "wf-dock",
            verdict: "all_done",
            checks: [{ id: "tests", ok: true, reason: "All passing" }],
            asked_items: [{ text: "fix pageCount", done: true }],
            summary: "Merged into main · 8 of 8 tests passing",
            next_step: null,
          },
          [{ key: "projectId", value: "shop" }],
        ),
      ],
      false,
      [],
    );

    const lead = daemon.state.subThreads.find((s) => s.id === "wf-dock:lead")!;
    const sub = daemon.state.subThreads.find((s) => s.id === "wf-dock:coder")!;

    // Lead agent view shows stamp instead of the word "done".
    const leadView = render(SubThreadView, { props: { sub: lead } });
    expect(screen.getByTestId("tam-stamp")).toBeInTheDocument();
    expect(screen.getByTestId("subthread-status")).not.toHaveTextContent(/\bdone\b/i);
    leadView.unmount();

    // Sub-agent view keeps a simple ✓ (no stamp).
    const subView = render(SubThreadView, { props: { sub } });
    expect(screen.queryByTestId("tam-stamp")).toBeNull();
    expect(screen.getByTestId("subthread-status")).toHaveTextContent("✓");
    subView.unmount();
  });

  it("localizes completion next-step action buttons in Arabic", () => {
    const cases: Array<{ action: string; label: string; expectedAr: string }> = [
      { action: "rerun_tests", label: "Re-run tests", expectedAr: "إعادة تشغيل الاختبارات" },
      { action: "address_review", label: "Address 1 review comment", expectedAr: "معالجة تعليق مراجعة واحد" },
      { action: "answer_decision", label: "Confirm completion", expectedAr: "تأكيد الإتمام" },
      { action: "continue", label: "Continue", expectedAr: "متابعة" },
    ];
    for (const c of cases) {
      resetAll();
      i18n.setExperimental(["arabic"]);
      i18n.setLocale("ar");
      daemon.state.projects = [makeProject("shop", "shop-utils")];
      daemon.state.activeProjectId = "shop";
      applyStoredEvents(
        daemon.state,
        [
          storedEv(
            "WORKFLOW.COMPLETION.CHECKED",
            {
              workflow_id: `wf-ar-${c.action}`,
              verdict: "not_finished",
              checks: [{ id: "tests_on_base", ok: false, reason: "Failed" }],
              asked_items: [],
              missing_items: [],
              summary: "Failed",
              next_step: { action: c.action, label: c.label },
            },
            [{ key: "projectId", value: "shop" }],
          ),
        ],
        false,
        [],
      );
      const { unmount } = render(OrcThread);
      expect(screen.getByTestId("completion-next-step")).toHaveTextContent(c.expectedAr);
      unmount();
    }
  });
});

describe("Status and account-switch wording cleanup", () => {
  it("shows a one-line plain reason for dock errors without raw error codes and uses consistent capitalisation", () => {
    daemon.state.projects = [makeProject("shop", "shop-utils")];
    daemon.state.activeProjectId = "shop";
    daemon.state.subThreads = [
      {
        id: "wf-1:implement",
        projectId: "shop",
        workflowId: "wf-1",
        workflowStage: true,
        agent: "implementer",
        title: "Implement",
        status: "error",
        failure: {
          code: "IMPLEMENT.TEST_COMMAND.MISSING",
          message: "Set a test command for this project.\nExtra stack line",
          details: {},
        },
        lines: [],
      },
      {
        id: "wf-1:plan",
        projectId: "shop",
        workflowId: "wf-1",
        workflowStage: true,
        agent: "planner",
        title: "Plan",
        status: "running",
        lines: [],
      },
    ];

    const dock = render(SubThreadDock);
    const tablist = screen.getByRole("tablist", { name: "Active sub-threads" });
    const errReason = within(tablist).getByTestId("dock-error-reason");
    expect(errReason).toHaveTextContent("Set a test command for this project.");
    expect(errReason.textContent).not.toContain("IMPLEMENT.TEST_COMMAND.MISSING");
    expect(errReason.textContent).not.toContain("Extra stack line");
    // Dock status dots use Sentence case.
    expect(within(tablist).getByRole("img", { name: "Working" })).toBeInTheDocument();
    expect(within(tablist).getByRole("img", { name: "Needs attention" })).toBeInTheDocument();
    dock.unmount();

    // Errored dock row without a structured failure still shows a plain one-line reason.
    daemon.state.subThreads = [
      {
        id: "wf-1:bare-err",
        projectId: "shop",
        workflowId: "wf-1",
        workflowStage: true,
        agent: "implementer",
        title: "Build",
        status: "error",
        lines: [],
      },
    ];
    const bareDock = render(SubThreadDock);
    const bareReason = within(screen.getByRole("tablist")).getByTestId("dock-error-reason");
    expect(bareReason).toHaveTextContent("This step needs attention");
    bareDock.unmount();

    // Message statuses use consistent Sentence case.
    const sent: AgentMessageSentItem = {
      kind: "agent_sent",
      id: "s-1",
      fromThreadId: "a",
      toThreadId: "b",
      toThreadTitle: "Worker",
      messageId: "m-1",
      mode: "auto",
      outcome: "queued",
      at: 0,
    };
    const sentView = render(AgentMessageRow, { props: { item: sent } });
    expect(screen.getByTestId("agent-outcome")).toHaveTextContent("Queued");
    sentView.unmount();

    const waitDone: AgentWaitItem = {
      kind: "agent_wait",
      id: "w-1",
      fromThreadId: "a",
      targetThreadId: "b",
      targetThreadTitle: "Worker",
      status: "finished",
      at: 0,
    };
    const waitView = render(AgentMessageRow, { props: { item: waitDone } });
    expect(screen.getByTestId("agent-wait-outcome")).toHaveTextContent("Done");
    waitView.unmount();
  });

  it("shows 'Back on {account}' ONLY for switches between different companies, never same-company accounts (Usage view; the status bar has no switch banner)", () => {
    // Same company (two Anthropic Claude accounts): NEVER say "Back on".
    daemon.state.accounts = [
      makeAccount("claude-personal", "Claude", "Personal", "anthropic"),
      makeAccount("claude-work", "Claude", "Work", "anthropic"),
    ];
    daemon.state.failover = [
      { id: "fo-same", at: Date.now(), from: "claude-work", to: "claude-personal", reason: "recovered", task: "Fix pageCount" },
    ];

    // The status bar's one provider-health control replaces the ⇆ counter and its "Back on" badge.
    const sameBar = render(StatusBar);
    expect(screen.queryByTestId("failover-indicator")).toBeNull();
    expect(screen.queryByTestId("recovered-indicator")).toBeNull();
    expect(screen.getByTestId("provider-health").getAttribute("aria-label") ?? "").not.toMatch(/Back on/);
    sameBar.unmount();

    const sameDash = render(ProvidersDashboard);
    expect(screen.getByTestId("recovery-indicator").textContent ?? "").not.toMatch(/Back on/);
    sameDash.unmount();

    // Same company via projection event: no "switched back" recovery notice.
    const state = initialDaemonState();
    const fx: Effect[] = [];
    applyStoredEvents(
      state,
      [
        storedEv("PROVIDER.QUOTA.UPDATED", { accountId: "claude-a", provider: "Claude", account: "Personal", vendor: "anthropic", billing: "subscription", status: "standby" }),
        storedEv("PROVIDER.QUOTA.UPDATED", { accountId: "claude-b", provider: "Claude", account: "Work", vendor: "anthropic", billing: "subscription", status: "active" }),
        storedEv("PROVIDER.QUOTA.RECOVERED", { accountId: "claude-a", switchedFrom: "claude-b", live: { pct: 5 } }),
      ],
      false,
      fx,
    );
    expect(fx.some((e) => e.type === "notice" && /switched back|Back on/i.test(e.message))).toBe(false);

    // Different companies (OpenAI -> Anthropic): DOES show "Back on".
    daemon.state.accounts = [
      makeAccount("claude-personal", "Claude", "Personal", "anthropic"),
      makeAccount("codex-pro", "ChatGPT", "Pro", "openai"),
    ];
    daemon.state.failover = [
      { id: "fo-cross", at: Date.now(), from: "codex-pro", to: "claude-personal", reason: "recovered", task: "Fix pageCount" },
    ];

    const diffBar = render(StatusBar);
    expect(screen.queryByTestId("recovered-indicator")).toBeNull();
    diffBar.unmount();

    const diffDash = render(ProvidersDashboard);
    expect(screen.getByTestId("recovery-indicator")).toHaveTextContent(/Back on Claude account Personal/);
    diffDash.unmount();
  });
});
