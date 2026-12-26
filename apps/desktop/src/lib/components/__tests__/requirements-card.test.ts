import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { TransportError } from "../../ipc/transport";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import { normalizeRun, requirements } from "../../requirements/requirements.svelte";
import { daemon } from "../../stores/daemon.svelte";
import RequirementsCard from "../canvas/RequirementsCard.svelte";

const question = { id: "q-1", text: "Who can export?", options: ["Admins"] };

function raw(runId: string, stage: "ask" | "approve", waitId: string) {
  return {
    run_id: runId,
    project_id: runId === "req-a" ? "a" : "b",
    thread_id: runId === "req-a" ? "orc:a" : "orc:b",
    status: "active",
    stage,
    round: 1,
    waiting_for_you: true,
    wait: {
      wait_id: waitId,
      stage_id: stage,
      kind: stage === "ask" ? "question" : "plan_decision",
      question: "",
      options: stage === "ask" ? [{ id: "answer", label: "Answer" }] : [{ id: "approve", label: "Approve" }, { id: "change", label: "Change" }],
      questions: stage === "ask" ? [question] : [],
    },
  };
}

afterEach(() => {
  i18n.setLocale("en");
  i18n.setExperimental([]);
  cleanup();
  requirements.reset();
  vi.restoreAllMocks();
});

describe("RequirementsCard", () => {
  it("never carries answers typed for one run into another with the same wait id", async () => {
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) =>
      args.op.op === "requirements_get" ? { ...raw("req-a", "ask", "wait-ask-1"), held_messages: [] } : {}) as never);
    const { rerender } = render(RequirementsCard, { props: { run: normalizeRun(raw("req-a", "ask", "wait-ask-1"))! } });
    await userEvent.type(screen.getByTestId("requirements-answer"), "Admins of A");
    await rerender({ run: normalizeRun(raw("req-b", "ask", "wait-ask-1"))! });
    await waitFor(() => expect(screen.getByTestId("requirements-answer")).toHaveValue(""));
  });

  it("enables approval only once the document of this approval is on screen", async () => {
    const replies: ((v: unknown) => void)[] = [];
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) =>
      args.op.op === "requirements_get" ? new Promise((resolve) => replies.push(resolve)) : {}) as never);
    render(RequirementsCard, { props: { run: normalizeRun(raw("req-a", "approve", "wait-approve-2"))! } });
    expect(screen.getByTestId("requirements-approve")).toBeDisabled();
    expect(screen.getByTestId("requirements-change")).toBeDisabled();
    expect(screen.getByTestId("requirements-document-loading")).toBeInTheDocument();
    await waitFor(() => expect(replies.length).toBe(1));
    // The previous revision (an older approval wait) is not what is being approved.
    replies[0]!({ ...raw("req-a", "approve", "wait-approve-1"), document: "OLD", held_messages: [] });
    await waitFor(() => expect(requirements.details["req-a"]?.document).toBe("OLD"));
    expect(screen.getByTestId("requirements-approve")).toBeDisabled();
    expect(screen.queryByTestId("requirements-document")).toBeNull();
    void requirements.load("req-a");
    await waitFor(() => expect(replies.length).toBe(2));
    replies[1]!({ ...raw("req-a", "approve", "wait-approve-2"), document: "NEW", held_messages: [] });
    await waitFor(() => expect(screen.getByTestId("requirements-document")).toHaveTextContent("NEW"));
    expect(screen.getByTestId("requirements-approve")).toBeEnabled();
  });

  it("sends a held message once, even when clicked twice", async () => {
    const sent: DaemonOp[] = [];
    let finish: (v: unknown) => void = () => {};
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      sent.push(args.op);
      if (args.op.op === "requirements_get") return { ...raw("req-a", "ask", "wait-ask-1"), held_messages: [{ message_id: "m-1", text: "Also dark mode" }] };
      if (args.op.op === "requirements_route") return new Promise((resolve) => (finish = resolve));
      return { runs: [] };
    }) as never);
    render(RequirementsCard, { props: { run: normalizeRun(raw("req-a", "ask", "wait-ask-1"))! } });
    const button = await screen.findByTestId("requirements-route-new");
    await userEvent.click(button);
    await userEvent.click(button);
    expect(button).toBeDisabled();
    expect(screen.getByTestId("requirements-route-answer")).toBeDisabled();
    finish({ route: "new_request" });
    expect(sent.filter((o) => o.op === "requirements_route")).toHaveLength(1);
  });

  it("drops a held message once its answer is taken, before any reload", async () => {
    const gets: ((v: unknown) => void)[] = [];
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      if (args.op.op === "requirements_get") {
        if (gets.length === 0) {
          gets.push(() => {});
          return { ...raw("req-a", "ask", "wait-ask-1"), held_messages: [{ message_id: "m-1", text: "Only admins" }] };
        }
        // Later reloads never answer: the card must not depend on them.
        return new Promise((resolve) => gets.push(resolve));
      }
      if (args.op.op === "requirements_route") return { route: "answer" };
      return { runs: [] };
    }) as never);
    render(RequirementsCard, { props: { run: normalizeRun(raw("req-a", "ask", "wait-ask-1"))! } });
    await userEvent.click(await screen.findByTestId("requirements-route-answer"));
    await waitFor(() => expect(screen.queryByTestId("requirements-route")).toBeNull());
  });

  it("lets the person dismiss a held message of an ended run", async () => {
    const sent: DaemonOp[] = [];
    let held = [{ message_id: "m-1", text: "Also dark mode" }];
    const ended = { ...raw("req-a", "ask", "wait-ask-1"), status: "completed", waiting_for_you: false, wait: null, held_count: 1 };
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      sent.push(args.op);
      if (args.op.op === "requirements_get") return { ...ended, held_count: held.length, held_messages: held };
      if (args.op.op === "requirements_route") {
        held = [];
        return { route: "dismiss" };
      }
      return { runs: [] };
    }) as never);
    render(RequirementsCard, { props: { run: normalizeRun(ended)! } });
    expect(await screen.findByTestId("requirements-route-new")).toBeInTheDocument();
    expect(screen.queryByTestId("requirements-route-answer")).toBeNull();
    await userEvent.click(screen.getByTestId("requirements-route-dismiss"));
    await waitFor(() => expect(screen.queryByTestId("requirements-route")).toBeNull());
    expect(sent).toContainEqual({ op: "requirements_route", run_id: "req-a", message_id: "m-1", route: "dismiss" });
  });

  // v0.1.43: the shell refused `dismiss` with "route must be answer or new_request", shown as is,
  // and the card stayed.
  it("never shows a raw validation error when Dismiss is refused, in English or Arabic", async () => {
    i18n.setExperimental(["arabic"]);
    for (const [locale, catalog] of [["en", en], ["ar", ar]] as const) {
      i18n.setLocale(locale);
      let held = [{ message_id: "m-1", text: "Confirmed: npm run test and npm run lint." }];
      const ended = { ...raw("req-a", "ask", "wait-ask-1"), status: "completed", waiting_for_you: false, wait: null, held_count: 1 };
      vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
        if (args.op.op === "requirements_get") return { ...ended, held_count: held.length, held_messages: held };
        if (args.op.op === "requirements_route") {
          // Resolved elsewhere meanwhile (another window): the reload drops the card.
          held = [];
          throw new TransportError("DAEMON_OP.INVALID", "route must be answer or new_request");
        }
        return { runs: [] };
      }) as never);
      render(RequirementsCard, { props: { run: normalizeRun(ended)! } });
      await userEvent.click(await screen.findByTestId("requirements-route-dismiss"));
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent(catalog["requirements.error.failed"]);
      expect(alert.textContent).not.toMatch(/route must be|new_request/);
      await waitFor(() => expect(screen.queryByTestId("requirements-route")).toBeNull());
      cleanup();
      requirements.reset();
      vi.restoreAllMocks();
    }
  });

  it("offers a held reply to Tamma's open question as that reply, while the run waits and after it ended", async () => {
    const sent: DaemonOp[] = [];
    const held = [{ message_id: "m-1", text: "Confirmed: npm run test and npm run lint.", tamma_asked: true }];
    let row: Record<string, unknown> = raw("req-a", "ask", "wait-ask-1");
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      sent.push(args.op);
      if (args.op.op === "requirements_get") return { ...row, held_count: held.length, held_messages: held };
      if (args.op.op === "requirements_route") return { route: args.op.route };
      return { runs: [] };
    }) as never);
    const { rerender } = render(RequirementsCard, { props: { run: normalizeRun(row)! } });
    // Both wait: the person says which one it answers.
    const card = await screen.findByTestId("requirements-route");
    expect(card).toHaveTextContent(en["requirements.route.tammaTitle"]);
    expect(screen.getByTestId("requirements-route-answer")).toHaveTextContent(en["requirements.route.answerQuestions"]);
    expect(screen.getByTestId("requirements-route-new")).toHaveTextContent(en["requirements.route.toTamma"]);
    expect(card).not.toHaveTextContent(en["requirements.route.newRequest"]);

    // The run ended (requirements approved): Tamma's question is still open, so the saved
    // message is offered as the answer to it, never only as a new request.
    row = { ...row, status: "completed", waiting_for_you: false, wait: null, held_count: 1 };
    await rerender({ run: normalizeRun(row)! });
    await waitFor(() => expect(screen.getByTestId("requirements-route")).toHaveTextContent(en["requirements.route.tammaEndedTitle"]));
    expect(screen.queryByTestId("requirements-route-answer")).toBeNull();
    const send = screen.getByTestId("requirements-route-new");
    expect(send).toHaveTextContent(en["requirements.route.sendAnswer"]);
    expect(send).toHaveAccessibleName(en["requirements.route.sendAnswerLabel"].replace("{message}", held[0]!.text));
    await userEvent.click(send);
    expect(sent).toContainEqual({ op: "requirements_route", run_id: "req-a", message_id: "m-1", route: "new_request" });
  });

  it("keeps the answer-or-new-request words for a message Tamma did not ask about", async () => {
    const ended = { ...raw("req-a", "ask", "wait-ask-1"), status: "completed", waiting_for_you: false, wait: null, held_count: 1 };
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) =>
      args.op.op === "requirements_get" ? { ...ended, held_messages: [{ message_id: "m-1", text: "Also dark mode", tamma_asked: false }] } : { runs: [] }) as never);
    render(RequirementsCard, { props: { run: normalizeRun(ended)! } });
    expect(await screen.findByTestId("requirements-route")).toHaveTextContent(en["requirements.route.endedTitle"]);
    expect(screen.getByTestId("requirements-route-new")).toHaveTextContent(en["requirements.route.newRequest"]);
  });

  it("shows waiting text, Update Tamma, and Continue when refused mid-run (EN and AR)", async () => {
    const { ui } = await import("../../stores/ui.svelte");
    const { updates } = await import("../../stores/updates.svelte");
    const settingsSpy = vi.spyOn(ui, "showSettings").mockImplementation(() => {});
    const checkSpy = vi.spyOn(updates, "check").mockResolvedValue();

    const sent: DaemonOp[] = [];
    const waiting = {
      ...raw("req-upd", "ask", "wait-ask-1"),
      work_workflow_id: "wf-req-1",
      waiting_for_you: false,
      wait: null,
      last_error: en["tammaAi.guide.updateRequiredWaiting"],
      last_error_code: "PROTOCOL.UPDATE_REQUIRED",
    };
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      sent.push(args.op);
      return args.op.op === "requirements_get" ? { ...waiting, held_messages: [] } : { runs: [] };
    }) as never);

    render(RequirementsCard, { props: { run: normalizeRun(waiting)! } });
    const status = screen.getByTestId("requirements-status");
    expect(status).toHaveTextContent("Gathering requirements — waiting for update");
    expect(status.textContent?.toLowerCase()).not.toMatch(/failed|stopped|finished/);
    const box = screen.getByTestId("requirements-update-required");
    expect(box).toHaveTextContent("Update Tamma to continue. This run is kept and goes on where it stopped.");
    expect(screen.queryByTestId("requirements-retrying")).toBeNull();
    const btn = screen.getByTestId("requirements-update-button");
    expect(btn).toHaveTextContent("Update Tamma");
    await userEvent.click(btn);
    expect(settingsSpy).toHaveBeenCalledWith("updates");
    expect(checkSpy).toHaveBeenCalled();

    const cont = screen.getByTestId("requirements-continue-button");
    expect(cont).toHaveTextContent("Continue");
    await userEvent.click(cont);
    expect(sent).toContainEqual({ op: "workflow_resume", workflow_id: "wf-req-1", wait: false });

    cleanup();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(RequirementsCard, { props: { run: normalizeRun(waiting)! } });
    expect(screen.getByTestId("requirements-update-required")).toHaveTextContent(ar["tammaAi.guide.updateRequiredWaiting"]);
    expect(screen.getByTestId("requirements-update-button")).toHaveTextContent(ar["tammaAi.guide.updateButton"]);
    expect(screen.getByTestId("requirements-continue-button")).toHaveTextContent(ar["completion.nextStep.continue"]);
  });

  it("shows not-available guidance and a working Continue instead of retrying text on WORKFLOW.NOT_AVAILABLE", async () => {
    const sent: DaemonOp[] = [];
    const unavailable = {
      ...raw("req-unavail", "ask", "wait-ask-1"),
      work_workflow_id: "wf-unavail-1",
      waiting_for_you: false,
      wait: null,
      last_error: en["tammaAi.guide.notAvailable"],
      last_error_code: "WORKFLOW.NOT_AVAILABLE",
    };
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      sent.push(args.op);
      return args.op.op === "requirements_get" ? { ...unavailable, held_messages: [] } : { runs: [] };
    }) as never);

    render(RequirementsCard, { props: { run: normalizeRun(unavailable)! } });
    expect(screen.getByTestId("requirements-status")).toHaveTextContent("Gathering requirements — waiting");
    const box = screen.getByTestId("requirements-not-available");
    expect(box).toHaveTextContent(en["tammaAi.guide.notAvailable"]);
    expect(screen.queryByTestId("requirements-retrying")).toBeNull();
    await userEvent.click(screen.getByTestId("requirements-continue-button"));
    expect(sent).toContainEqual({ op: "workflow_resume", workflow_id: "wf-unavail-1", wait: false });
  });

  it("passes run_id on Continue when a requirements run has no parent work run", async () => {
    const sent: DaemonOp[] = [];
    const standalone = {
      ...raw("req-standalone", "ask", "wait-ask-1"),
      work_workflow_id: null,
      waiting_for_you: false,
      wait: null,
      last_error: en["tammaAi.guide.updateRequiredWaiting"],
      last_error_code: "PROTOCOL.UPDATE_REQUIRED",
    };
    vi.spyOn(daemon, "request").mockImplementation((async (_c: string, args: { op: DaemonOp }) => {
      sent.push(args.op);
      return args.op.op === "requirements_get" ? { ...standalone, held_messages: [] } : { runs: [] };
    }) as never);

    render(RequirementsCard, { props: { run: normalizeRun(standalone)! } });
    await userEvent.click(screen.getByTestId("requirements-continue-button"));
    expect(sent).toContainEqual({
      op: "requirements_resume",
      project_id: "b",
      thread_id: "orc:b",
      run_id: "req-standalone",
    });
  });

  it("shows no update or retrying text on a cancelled requirements run that kept last_error", () => {
    const cancelled = {
      ...raw("req-cancel", "ask", "wait-ask-1"),
      status: "cancelled",
      waiting_for_you: false,
      wait: null,
      last_error: en["tammaAi.guide.updateRequiredWaiting"],
      last_error_code: "PROTOCOL.UPDATE_REQUIRED",
    };
    vi.spyOn(daemon, "request").mockResolvedValue({ ...cancelled, held_messages: [] } as never);

    render(RequirementsCard, { props: { run: normalizeRun(cancelled)! } });
    expect(screen.getByTestId("requirements-status")).toHaveTextContent(en["requirements.status.ended.cancelled"]);
    expect(screen.queryByTestId("requirements-update-required")).toBeNull();
    expect(screen.queryByTestId("requirements-retrying")).toBeNull();
    expect(screen.getByTestId("requirements-card").textContent).not.toContain(en["tammaAi.guide.updateRequiredWaiting"]);
  });

  it("says why a stopped requirements run stopped, without promising another try", () => {
    const why = "The project folder is gone.";
    const halted = { ...raw("req-halt", "ask", "wait-ask-1"), status: "halted", waiting_for_you: false, wait: null, last_error: why };
    vi.spyOn(daemon, "request").mockResolvedValue({ ...halted, held_messages: [] } as never);

    render(RequirementsCard, { props: { run: normalizeRun(halted)! } });
    expect(screen.getByTestId("requirements-stopped-why").textContent).toBe(why);
    expect(screen.queryByTestId("requirements-retrying")).toBeNull();
  });
});
