import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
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
});
