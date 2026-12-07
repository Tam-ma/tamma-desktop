import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { AgentWaitItem } from "../../ipc/types";
import AgentMessageRow from "./AgentMessageRow.svelte";
import AgentMessageBubble from "./AgentMessageBubble.svelte";

afterEach(cleanup);
const statusCopy = { waiting: "Waiting on", finished: "Done", timed_out: "Timed out" } satisfies Record<
  AgentWaitItem["status"],
  string
>;
it.each(Object.entries(statusCopy))("opens the target thread of a %s wait", async (status, label) => {
  const onOpenThread = vi.fn();
  render(AgentMessageRow, {
    item: {
      kind: "agent_wait",
      id: "wait",
      fromThreadId: "sender",
      targetThreadId: "target",
      targetThreadTitle: "Review",
      status: status as AgentWaitItem["status"],
      at: 1,
      finishedAt: 2,
    },
    onOpenThread,
  });
  expect(screen.getByTestId("agent-message-row")).toHaveTextContent(label);
  await fireEvent.click(screen.getByRole("button", { name: "Review" }));
  expect(onOpenThread).toHaveBeenCalledExactlyOnceWith("target");
});
it.each([
  ["steer", "", "Delivered right away"],
  ["queue", "", "Queued"],
  ["auto", "steer", "Delivered right away"],
  ["auto", "queue", "Queued"],
  ["auto", "blocked_by_policy", "Blocked by policy"],
])("renders mode %s with delivery outcome %s", async (mode, outcome, label) => {
  const onOpenThread = vi.fn();
  render(AgentMessageRow, {
    targetTitle: "  Design  ",
    onOpenThread,
    item: {
      kind: "agent_sent",
      id: "row",
      fromThreadId: "origin",
      toThreadId: "target",
      at: 1,
      mode,
      outcome,
      messageId: "message",
    },
  });
  expect(screen.getByTestId("agent-outcome")).toHaveTextContent(label);
  await fireEvent.click(screen.getByRole("button", { name: "Design" }));
  expect(onOpenThread).toHaveBeenCalledExactlyOnceWith("target");
});
it("renders a durable message with missing sender identity without an unusable thread link", () => {
  render(AgentMessageBubble, {
    message: { id: "message", threadId: "target", at: 1, text: "Progress", senderKind: "agent", hop: 0 },
    senderTitle: "Review",
  });
  expect(screen.getByRole("article")).toHaveTextContent("Progress");
  expect(screen.queryByRole("button")).toBeNull();
  expect(screen.queryByTestId("agent-message-hop")).toBeNull();
});
