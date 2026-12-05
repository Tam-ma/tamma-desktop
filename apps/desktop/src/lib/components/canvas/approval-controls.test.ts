import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import ApprovalCard from "./ApprovalCard.svelte";

const approval = { turnId: "turn", requestId: "request", toolName: "Bash", summary: "Run tests",
  detail: "pnpm test", expiresAt: 100 };

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("blocks both responses at the deadline while keeping the proposed command readable", async () => {
  const request = vi.spyOn(daemon, "request").mockResolvedValue({});
  const { rerender } = render(ApprovalCard, { approval, now: 99 });
  expect(screen.getByTestId("approval-approve")).toBeEnabled();
  await rerender({ now: 100 });
  for (const id of ["approval-approve", "approval-deny"]) {
    expect(screen.getByTestId(id)).toBeDisabled();
    screen.getByTestId(id).click();
  }
  expect(request).not.toHaveBeenCalled();
  expect(screen.getByTestId("approval-detail")).toHaveTextContent("pnpm test");
});

// BUG: optional chaining resolves successfully when the clipboard API is absent and the card reports Copied.
it.fails("only confirms copying the tool input if a clipboard actually received it", async () => {
  vi.stubGlobal("navigator", Object.create(navigator, { clipboard: { value: undefined } }));
  render(ApprovalCard, { approval, now: 0 });
  const button = screen.getByTestId("approval-copy");
  const label = button.textContent;
  await fireEvent.click(button);
  expect(button.textContent).toBe(label);
});
