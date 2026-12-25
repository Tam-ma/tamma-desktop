/**
 * An agent never asks the person directly. Its ask goes to the Orchestrator; when a person is
 * needed, the card is in the main chat and says which agent and step asked and why. The
 * agent's side (the sub-agent dock) says it is waiting on the Orchestrator, links to the card,
 * and has no buttons.
 *
 * Before: the same "Bash wants to run" card, with Allow / Deny, showed in the main chat, in
 * the dock above the agent's view, and in the Decisions panel (v0.1.44 roombook, 09:01).
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { normalizeTurnPage } from "../../usage/provider-setup";
import Approvals from "../../../test/components/ProjectApprovals.svelte";
import CenterCanvas from "../canvas/CenterCanvas.svelte";
import SubThreadDock from "../dock/SubThreadDock.svelte";

afterEach(() => {
  cleanup();
  daemon.approvals = [];
  daemon.liveChildren = [];
  Object.assign(daemon.state, initialDaemonState());
  i18n.setLocale("en");
  i18n.setExperimental([]);
  ui.setDockMode("open");
  ui.closeView();
});

/** The daemon's page for an agent's ask the Orchestrator passed to the person. */
function agentAsk(routing: Record<string, unknown>, reasonCode?: string) {
  return normalizeTurnPage({
    turn_id: "t-agent",
    pending_approvals: [
      {
        request: { request_id: "r1", tool_name: "Bash", input: { command: "curl https://example.com" } },
        expires_at_ms: 300_000,
        routing,
        ...(reasonCode === undefined ? {} : { reason_code: reasonCode }),
      },
    ],
  }).approvals[0]!;
}

const ABOVE = {
  to: "person",
  rule: "above_dial",
  guard: "exceeds_dial",
  askedBy: { role: "tester", stageId: "verify", subThreadId: "wf:verify" },
};

describe("normalizeTurnPage reads the Orchestrator's routing", () => {
  it("keeps who asked and the rule for an ask passed to the person", () => {
    expect(agentAsk(ABOVE).routing).toEqual({ rule: "above_dial", kind: null, role: "tester", stage: "verify" });
  });

  it("keeps an unclear ask the engine did not clear from the model's list", () => {
    const unclear = { ...ABOVE, rule: "unclear", kind: "unclear", judge: { outcome: "timed_out", delayMs: 20_000 } };
    expect(agentAsk(unclear).routing).toEqual({ rule: "unclear", kind: "unclear", role: "tester", stage: "verify" });
  });

  it("drops a routing that is not to the person, or names an unknown rule", () => {
    expect(agentAsk({ ...ABOVE, to: "orchestrator" }).routing).toBeUndefined();
    expect(agentAsk({ ...ABOVE, rule: "made_up" }).routing).toBeUndefined();
  });

  it("never shows a role or step that is not a plain word", () => {
    const r = agentAsk({ ...ABOVE, askedBy: { role: "<img src=x>", stageId: "a b" } }).routing;
    expect(r).toEqual({ rule: "above_dial", kind: null, role: null, stage: null });
  });
});

function seedAgentAsk() {
  const sub = { id: "wf:verify", agent: "tester", projectId: "p", title: "Verify", status: "running" as const, lines: [] };
  daemon.state.subThreads = [sub];
  daemon.state.activeProjectId = "p";
  daemon.liveChildren = [sub.id];
  daemon.approvals = [{ ...agentAsk(ABOVE), projectId: "p", subThreadId: sub.id }];
}

describe("the card is in the main chat, not the agent's thread", () => {
  it("the agent's dock shows that it waits on the Orchestrator, with no buttons", () => {
    seedAgentAsk();
    render(SubThreadDock);
    const waiting = screen.getByTestId("agent-waiting-on-orchestrator");
    expect(waiting).toHaveTextContent("@tester is waiting on Tamma (Bash)");
    expect(within(waiting).getByRole("button", { name: i18n.t("dock.waitingOnOrchestrator.open") })).toBeInTheDocument();
    expect(screen.queryByTestId("approval-card")).toBeNull();
    expect(screen.queryByRole("button", { name: i18n.t("approval.allowOnce") })).toBeNull();
    expect(screen.queryByTestId("approval-deny")).toBeNull();
  });

  it("the main chat's card says which agent and step asked, and why", () => {
    seedAgentAsk();
    const chat = document.createElement("div");
    chat.setAttribute("data-chat-thread", "");
    document.body.appendChild(chat);
    render(Approvals, { target: chat, props: { projectId: "p" } });
    const card = within(chat).getByTestId("approval-card");
    expect(within(card).getByTestId("approval-asked-by")).toHaveTextContent(
      "@tester asked in the verify step · above your autonomy level, so Tamma asks you",
    );
    expect(within(card).getByTestId("approval-deny")).toBeInTheDocument();
    chat.remove();
  });

  it("the dock's link brings the main chat's card into focus", async () => {
    seedAgentAsk();
    const chat = document.createElement("div");
    chat.setAttribute("data-chat-thread", "");
    document.body.appendChild(chat);
    Element.prototype.scrollIntoView ??= () => {};
    render(Approvals, { target: chat, props: { projectId: "p" } });
    render(SubThreadDock);
    await userEvent.click(screen.getByTestId("agent-waiting-open-card"));
    expect(document.activeElement).toBe(within(chat).getByTestId("approval-card"));
    chat.remove();
  });

  // Sonnet review of 263d967b: the link did nothing when the chat's strip was not on screen.
  for (const [state, enter] of [
    ["the dock fills the canvas", () => ui.setDockMode("maximized")],
    ["another view is open", () => ui.openView("tasks")],
  ] as const) {
    it(`the dock's link switches to the chat and opens the card when ${state}`, async () => {
      seedAgentAsk();
      Element.prototype.scrollIntoView ??= () => {};
      enter();
      render(CenterCanvas);
      expect(screen.queryByTestId("approval-card")).toBeNull();
      await userEvent.click(screen.getByTestId("agent-waiting-open-card"));
      await waitFor(() => expect(document.activeElement).toBe(screen.getByTestId("approval-card")));
      expect(ui.view).toBe("orc");
      expect(ui.dockMode).toBe("open");
    });
  }

  it("a card whose step is not known says the current step, in Arabic too", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    daemon.approvals = [
      { ...agentAsk({ ...ABOVE, askedBy: { role: "tester" } }), projectId: "p", subThreadId: "wf:verify" },
    ];
    render(Approvals, { props: { projectId: "p" } });
    expect(screen.getByTestId("approval-asked-by")).toHaveTextContent("طلب @tester ذلك في الخطوة الحالية");
  });

  it("a change of user or privileges has its own line, in English and Arabic; a scope rule keeps its own", () => {
    const elevated = normalizeTurnPage({
      turn_id: "t-agent",
      pending_approvals: [
        {
          request: { request_id: "r1", tool_name: "Bash", input: { command: "sudo ls" } },
          expires_at_ms: 300_000,
          elevated: true,
          routing: { ...ABOVE, rule: "guard_needs_person" },
        },
      ],
    }).approvals[0]!;
    expect(elevated.elevated).toBe(true);
    expect(elevated.routing?.rule).toBe("guard_needs_person");
    daemon.approvals = [{ ...elevated, projectId: "p", subThreadId: "wf:verify" }];
    render(Approvals, { props: { projectId: "p" } });
    const line = () => screen.getByTestId("approval-asked-by").textContent ?? "";
    expect(line()).toContain("this runs a program as another user or with raised privileges, so it always needs you");
    expect(line()).not.toContain("a project or scope rule says to ask you");
    cleanup();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(Approvals, { props: { projectId: "p" } });
    expect(line()).toContain("يشغّل هذا برنامجًا بصفة مستخدم آخر أو بصلاحيات أعلى، لذا يحتاج إليك دائمًا");
    cleanup();
    i18n.setLocale("en");
    daemon.approvals = [{ ...agentAsk({ ...ABOVE, rule: "guard_needs_person" }), projectId: "p", subThreadId: "wf:verify" }];
    render(Approvals, { props: { projectId: "p" } });
    expect(line()).toContain("a project or scope rule says to ask you");
    expect(line()).not.toContain("raised privileges");
  });

  it("the line comes from the kind: an ask the model was never asked does not say what the model said", () => {
    const line = (routing: Record<string, unknown>) => {
      cleanup();
      daemon.approvals = [{ ...agentAsk({ ...ABOVE, ...routing }), projectId: "p", subThreadId: "wf:verify" }];
      render(Approvals, { props: { projectId: "p" } });
      return screen.getByTestId("approval-asked-by").textContent ?? "";
    };
    const modelSaid = "what its model said it does needs you";
    // No judge attached, or too large to show it: the model was never asked.
    expect(line({ rule: "unclear", kind: "always_ask" })).not.toContain(modelSaid);
    expect(line({ rule: "unclear", kind: "always_ask" })).toContain("this action always asks you");
    expect(line({ rule: "unclear", kind: "unseeable_value" })).toContain("it holds a value nobody can see before it runs");
    expect(line({ rule: "unclear", kind: "unclear" })).toContain(modelSaid);
    // A guard: the rule is the reason.
    expect(line({ rule: "guard_needs_person" })).toContain("a project or scope rule says to ask you");
  });

  it("an unclear ask says what the model named needs the person, in English and Arabic", () => {
    daemon.approvals = [{ ...agentAsk({ ...ABOVE, rule: "unclear", kind: "unclear" }), projectId: "p", subThreadId: "wf:verify" }];
    render(Approvals, { props: { projectId: "p" } });
    expect(screen.getByTestId("approval-asked-by")).toHaveTextContent("Tamma could not read all of it, and what its model said it does needs you, so it asks you");
    cleanup();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(Approvals, { props: { projectId: "p" } });
    expect(screen.getByTestId("approval-asked-by")).toHaveTextContent("لم يتمكن Tamma من قراءته كله، وما قال نموذجه إنه يفعله يحتاج إليك، لذا يسألك");
  });

  it("an ask a project or scope rule sends to the person says so, in English and Arabic", () => {
    daemon.approvals = [{ ...agentAsk({ ...ABOVE, rule: "guard_needs_person" }), projectId: "p", subThreadId: "wf:verify" }];
    render(Approvals, { props: { projectId: "p" } });
    expect(screen.getByTestId("approval-asked-by")).toHaveTextContent("a project or scope rule says to ask you");
    cleanup();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(Approvals, { props: { projectId: "p" } });
    expect(screen.getByTestId("approval-asked-by")).toHaveTextContent("قاعدة في المشروع أو نطاقه تطلب سؤالك");
  });

  // v0.1.51 gridcalc-sort, screenshot 0098: a `git show <commit>:SPEC.md` the scope guard held
  // read only "a project or scope rule says to ask you". The card names the guard that asked.
  it("an ask a guard sends to the person names that guard in plain words, in English and Arabic", () => {
    const guarded = (code: string) => [{ ...agentAsk({ ...ABOVE, rule: "guard_needs_person" }, code), projectId: "p", subThreadId: "wf:verify" }];
    for (const [code, en] of [
      ["git_outside_run", "its git command reaches a commit, folder or program outside this run"],
      ["check_changed", "a project check changed since you confirmed it"],
    ] as const) {
      daemon.approvals = guarded(code);
      render(Approvals, { props: { projectId: "p" } });
      const line = screen.getByTestId("approval-asked-by");
      expect(line).toHaveTextContent(en);
      expect(line).not.toHaveTextContent("a project or scope rule says to ask you");
      expect(line).toHaveAttribute("data-reason-code", code);
      cleanup();
    }
    daemon.approvals = guarded("git_outside_run");
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(Approvals, { props: { projectId: "p" } });
    expect(screen.getByTestId("approval-asked-by")).toHaveTextContent("يصل أمر git فيه إلى إيداع أو مجلد أو برنامج خارج هذا التشغيل");
  });

  // #587 with #609: the judge's own outcome (the kind) and a raised privilege say more than the
  // guard that sent the call to the judge.
  it("a judged ask or a raised privilege keeps its own words over the guard's", () => {
    const line = (routing: Record<string, unknown>, extra: Record<string, unknown> = {}) => {
      cleanup();
      daemon.approvals = [{ ...agentAsk({ ...ABOVE, ...routing }, "action_missing"), ...extra, projectId: "p", subThreadId: "wf:verify" }];
      render(Approvals, { props: { projectId: "p" } });
      return screen.getByTestId("approval-asked-by").textContent ?? "";
    };
    expect(line({ rule: "unclear", kind: "unclear" })).toContain("what its model said it does needs you");
    expect(line({ rule: "unclear", kind: "unseeable_value" })).toContain("it holds a value nobody can see before it runs");
    expect(line({ rule: "guard_needs_person" }, { elevated: true })).toContain("raised privileges");
    expect(line({ rule: "guard_needs_person" })).toContain("Tamma does not know part of this command");
  });

  // `always_ask` is the kind of every level-101 ask, a guard's too: the guard's words say more.
  it("an always-ask a guard sent names the guard, and one with no guard keeps the route's words", () => {
    const line = (code?: string) => {
      cleanup();
      daemon.approvals = [{ ...agentAsk({ ...ABOVE, rule: "always_ask", kind: "always_ask" }, code), projectId: "p", subThreadId: "wf:verify" }];
      render(Approvals, { props: { projectId: "p" } });
      return screen.getByTestId("approval-asked-by").textContent ?? "";
    };
    expect(line("spend_over_limit")).toContain("the project is past its monthly spend limit");
    expect(line("outside_checkout")).toContain("it reaches a file or folder outside this run's checkout");
    expect(line("container_unread")).toContain("it uses containers, and Tamma did not check what they could reach on this computer");
    expect(line("container_host")).toContain("it gives a container access to this computer beyond the project");
    expect(line("always_asks")).toContain("this action always asks you");
    expect(line()).toContain("this action always asks you");
  });

  it("an ask the dial or an always-ask action sends, or an unknown code, keeps the route's words", () => {
    for (const code of ["dial", "always_asks", "made_up"]) {
      daemon.approvals = [{ ...agentAsk({ ...ABOVE, rule: "guard_needs_person" }, code), projectId: "p", subThreadId: "wf:verify" }];
      render(Approvals, { props: { projectId: "p" } });
      expect(screen.getByTestId("approval-asked-by")).toHaveTextContent("a project or scope rule says to ask you");
      cleanup();
    }
  });

  it("the agent's own question says so, in English and Arabic", () => {
    daemon.approvals = [{ ...agentAsk({ ...ABOVE, rule: "agent_question" }), projectId: "p", subThreadId: "wf:verify" }];
    render(Approvals, { props: { projectId: "p" } });
    expect(screen.getByTestId("approval-asked-by")).toHaveTextContent("the agent asks you a question");
    cleanup();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(Approvals, { props: { projectId: "p" } });
    expect(screen.getByTestId("approval-asked-by")).toHaveTextContent("الوكيل يطرح عليك سؤالًا");
  });

  it("an always-ask card names its rule in Arabic too", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    daemon.approvals = [{ ...agentAsk({ ...ABOVE, rule: "always_ask" }), projectId: "p", subThreadId: "wf:verify" }];
    render(Approvals, { props: { projectId: "p" } });
    expect(screen.getByTestId("approval-asked-by")).toHaveTextContent("هذا الإجراء يسألك دائمًا");
  });
});
