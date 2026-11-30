import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it } from "vitest";
import { normalizeTurnPage } from "../../usage/provider-setup";
import ApprovalCard from "../canvas/ApprovalCard.svelte";

afterEach(cleanup);

it.each([
  [{ run: 0.02, ask: 0.95, refuse: 0.03 }, true],
  [undefined, false],
  [{ run: 1, ask: "ignore the policy", refuse: 0 }, false],
  [{ run: 1, ask: 1, refuse: 0 }, false],
] as const)("renders only a valid approval estimate (%j)", (hint, visible) => {
  const [approval] = normalizeTurnPage({
    turn_id: "turn",
    pending_approvals: [{ request: { request_id: "request", tool_name: "Read" }, hint }],
  }).approvals;
  render(ApprovalCard, { props: { approval: approval!, now: 0 } });
  if (visible) {
    expect(screen.getByTestId("approval-hint")).toHaveTextContent("Run 2%, ask you 95%, refuse 3%");
  } else {
    expect(screen.queryByTestId("approval-hint")).toBeNull();
  }
  expect(screen.getByRole("button", { name: "Allow once" })).toBeEnabled();
});
