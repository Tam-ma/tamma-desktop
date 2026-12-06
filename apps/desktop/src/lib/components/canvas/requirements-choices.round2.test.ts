import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { en } from "../../i18n/catalog.en";
import { requirements, normalizeRun } from "../../requirements/requirements.svelte";
import { daemon } from "../../stores/daemon.svelte";
import RequirementsCard from "./RequirementsCard.svelte";

afterEach(() => {
  cleanup();
  requirements.reset();
  vi.restoreAllMocks();
});

function show(plan: boolean) {
  const choices = plan ? ["approve", "change"] : ["answer", "proceed", "escalate"];
  const row = {
    run_id: "req",
    project_id: "repo",
    thread_id: "orc:repo",
    stage: plan ? "approve" : "ask",
    status: "active",
    waiting_for_you: true,
    last_error: "Retrying",
    wait: {
      wait_id: "current",
      kind: plan ? "plan_decision" : "question",
      options: choices.map((id) => ({ id, label: id })),
      questions: [{ id: "q", text: "Which audience?", options: ["Everyone"] }],
    },
  };
  const ops: DaemonOp[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: DaemonOp };
    ops.push(op);
    if (op.op === "requirements_get")
      return {
        ...row,
        document: "Draft for release",
        assumption_reason: "round_cap",
        held_messages: [{ message_id: "msg", text: "A clarification" }],
      };
    return { runs: [] };
  });
  render(RequirementsCard, { run: normalizeRun(row)! });
  return ops;
}
it.each(["answer", "proceed", "escalate", "approve", "change"] as const)(
  "submits the displayed %s choice for this run and wait",
  async (choice) => {
    const plan = choice === "approve" || choice === "change";
    const ops = show(plan);
    if (plan) {
      expect(await screen.findByTestId("requirements-document")).toHaveTextContent("Draft for release");
      expect(screen.getByTestId("requirements-assumed")).toBeVisible();
    }
    const extra: Record<string, unknown> = {};
    if (choice === "change") {
      await fireEvent.click(screen.getByTestId("requirements-change"));
      expect(screen.getByTestId("requirements-send-change")).toBeDisabled();
      await fireEvent.input(screen.getByTestId("requirements-change-text"), {
        target: { value: "  Keep the examples  " },
      });
      extra["change"] = "Keep the examples";
    }
    if (choice === "answer") {
      await fireEvent.click(screen.getByTestId("requirements-suggested"));
      await fireEvent.input(screen.getByTestId("requirements-note"), { target: { value: "  Include guests  " } });
      extra["answers"] = [{ question_id: "q", answer: "Everyone" }];
      extra["note"] = "Include guests";
    }
    const button = choice === "answer" ? "send" : choice === "change" ? "send-change" : choice;
    await fireEvent.click(screen.getByTestId("requirements-" + button));
    expect(ops.filter((op) => op.op === "requirements_respond")).toEqual([
      {
        op: "requirements_respond",
        wait_id: "current",
        run_id: "req",
        choice,
        command_id: expect.any(String),
        ...extra,
      },
    ]);
  },
);
it("routes the held text back into the questions and cancels the displayed run", async () => {
  const ops = show(false);
  await fireEvent.click(await screen.findByTestId("requirements-route-answer"));
  expect(ops).toContainEqual(
    expect.objectContaining({ op: "requirements_route", run_id: "req", message_id: "msg", route: "answer" }),
  );
  await fireEvent.click(screen.getByTestId("requirements-cancel"));
  expect(ops).toContainEqual(expect.objectContaining({ op: "requirements_cancel", run_id: "req" }));
});

it("keeps a held message available after a refused route and says so in plain words", async () => {
  show(false);
  const route = await screen.findByTestId("requirements-route-new");
  vi.mocked(daemon.request).mockRejectedValueOnce(new Error("Route refused"));
  await fireEvent.click(route);
  expect(await screen.findByRole("alert")).toHaveTextContent(en["requirements.error.failed"]);
  expect(screen.getByRole("alert")).not.toHaveTextContent("Route refused");
  await waitFor(() => expect(route).toBeEnabled());
  expect(screen.getByTestId("requirements-route")).toHaveTextContent("A clarification");
});
