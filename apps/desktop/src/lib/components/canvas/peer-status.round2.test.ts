import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it } from "vitest";
import type { PeerMessageItem } from "../../ipc/types";
import OrcRow from "./OrcRow.svelte";

afterEach(cleanup);
const copy = {
  queued_offline: "Waiting for Build to come online",
  pending_approval: "Waiting for your approval",
  sent: "Sent",
  acked: "Delivered",
  replied: "Replied",
  timed_out: "Timed out",
  rejected: "Declined",
} satisfies Record<PeerMessageItem["status"], string>;
it.each(Object.entries(copy))("renders the projected %s status and its associated reply", (status, expected) => {
  const inbound = status === "replied";
  render(OrcRow, {
    item: {
      kind: "peer_message",
      id: "row",
      messageId: "msg",
      direction: inbound ? "inbound" : "outbound",
      remote: !inbound,
      fromComputer: "Review",
      fromProjectId: "source",
      toProjectId: "target",
      toComputer: "Build",
      text: "Please check",
      reply: inbound ? "Reviewed" : null,
      metadataKeys: [],
      status: status as PeerMessageItem["status"],
      at: 1,
    },
  });
  const row = screen.getByTestId("peer-message-row");
  expect(row).toHaveTextContent(expected);
  expect(row).toHaveTextContent("Please check");
  if (inbound) expect(screen.getByTestId("peer-message-reply")).toHaveTextContent("Reviewed");
  else expect(screen.queryByTestId("peer-message-reply")).toBeNull();
});
