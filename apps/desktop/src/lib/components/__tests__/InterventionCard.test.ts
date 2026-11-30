import { render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import type { InterventionItem } from "../../ipc/types";
import InterventionCard from "../canvas/InterventionCard.svelte";

const card = (over: Partial<InterventionItem> = {}): InterventionItem => ({
  kind: "intervention",
  id: "iv",
  subThreadId: "st-astra",
  agent: "astra",
  userText: "reject unknown params",
  agentReply: "done, with tests",
  at: 0,
  silent: true,
  orcTokens: 0,
  ...over,
});

describe("InterventionCard", () => {
  it("shows the silent direct-steer label collapsed by default and expands on click", async () => {
    render(InterventionCard, { props: { card: card() } });
    const toggle = screen.getByRole("button", { name: /Direct → @astra · Sent directly, no orc turn/ });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(toggle.textContent).not.toMatch(/\b0 orc tokens|zero/i);
    expect(screen.queryByTestId("orc-token-badge")).toBeNull();
    expect(screen.queryByText("done, with tests", { exact: false })).toBeNull();
    await userEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText(/done, with tests/)).toBeInTheDocument();
  });

  it("is honest about orc token cost when @orc was addressed", () => {
    render(InterventionCard, { props: { card: card({ silent: false, orcTokens: 412 }) } });
    expect(screen.getByRole("button", { name: /@orc notified · 412 orc tokens/ })).toBeInTheDocument();
  });
});
