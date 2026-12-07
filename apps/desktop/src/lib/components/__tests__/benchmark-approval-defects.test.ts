/**
 * Benchmark defects on the tool approval card and the tool steps in a reply.
 *
 * - v0.1.40 gridcalc n=376: Deny gave the person no place to say why, although the daemon
 *   forwards a reason to the agent (`provider.turn.approval.respond` takes `reason`).
 * - v0.1.40 gridcalc n=397: a long Bash command showed in a box capped at a few lines that
 *   keyboard users could not scroll, so the whole command could not be read before deciding.
 * - v0.1.39 roombook n=16: a tool step that simply failed read "needs attention", with no card
 *   or button to act on.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { formatToolStep } from "../../stores/chat-stream";
import { normalizeTurnPage } from "../../usage/provider-setup";
import ApprovalCard from "../canvas/ApprovalCard.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  i18n.setLocale("en");
});

const LONG_COMMAND = [
  "cd '/work/tree' && node --input-type=module - <<'EOF'",
  ...Array.from({ length: 40 }, (_, i) => `const step${i} = await run(${i});`),
  "EOF",
].join("\n");

/** jsdom has no layout: the box holds 600px of command and shows 192px while capped. */
function commandOverflows(): void {
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockReturnValue(600);
  vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(function (this: Element) {
    return (this as HTMLElement).style.maxHeight ? 192 : 600;
  });
}

const approvalFor = (command: string) =>
  normalizeTurnPage({
    turn_id: "t1",
    pending_approvals: [{ request: { request_id: "r1", tool_name: "Bash", input: { command } }, expires_at_ms: 120_000 }],
  }).approvals[0]!;

function sentOps(request: ReturnType<typeof vi.spyOn>): Record<string, unknown>[] {
  return request.mock.calls
    .filter((c: unknown[]) => c[0] === "daemon_call")
    .map((c: unknown[]) => (c[1] as { op: Record<string, unknown> }).op);
}

describe("Deny with a reason (v0.1.40 gridcalc n=376)", () => {
  it("lets the person tell the agent why, and sends it with the denial", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    const onResolved = vi.fn();
    render(ApprovalCard, { props: { approval: approvalFor("rm -rf ../elsewhere"), now: 0, onResolved } });

    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denyWithReason") }));
    const reason = screen.getByRole("textbox", { name: i18n.t("approval.denyReasonLabel") });
    await userEvent.type(reason, "It writes outside the project folder.");
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denySend") }));

    await waitFor(() => expect(onResolved).toHaveBeenCalledWith("deny"));
    expect(sentOps(request)).toEqual([
      {
        op: "provider_approval_respond",
        turn_id: "t1",
        request_id: "r1",
        decision: "deny",
        reason: "It writes outside the project folder.",
      },
    ]);
  });

  it("keeps plain Deny one click, with no reason", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    render(ApprovalCard, { props: { approval: approvalFor("ls"), now: 0 } });
    await userEvent.click(screen.getByTestId("approval-deny"));
    await waitFor(() => expect(sentOps(request)).toHaveLength(1));
    expect(sentOps(request)[0]).toEqual({ op: "provider_approval_respond", turn_id: "t1", request_id: "r1", decision: "deny" });
  });

  it("closing the reason field without sending denies nothing", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    render(ApprovalCard, { props: { approval: approvalFor("ls"), now: 0 } });
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denyWithReason") }));
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denyReasonCancel") }));
    expect(screen.queryByRole("textbox", { name: i18n.t("approval.denyReasonLabel") })).toBeNull();
    expect(sentOps(request)).toEqual([]);
  });

  it("puts focus in the reason field, and back on its button when cancelled", async () => {
    render(ApprovalCard, { props: { approval: approvalFor("ls"), now: 0 } });
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denyWithReason") }));
    expect(document.activeElement).toBe(screen.getByRole("textbox", { name: i18n.t("approval.denyReasonLabel") }));
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denyReasonCancel") }));
    expect(document.activeElement).toBe(screen.getByRole("button", { name: i18n.t("approval.denyWithReason") }));
  });

  it("refuses a reason that is only spaces", async () => {
    render(ApprovalCard, { props: { approval: approvalFor("ls"), now: 0 } });
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denyWithReason") }));
    await userEvent.type(screen.getByRole("textbox", { name: i18n.t("approval.denyReasonLabel") }), "   ");
    expect(screen.getByRole("button", { name: i18n.t("approval.denySend") })).toBeDisabled();
  });

  it("sends the reason without its surrounding spaces", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    render(ApprovalCard, { props: { approval: approvalFor("ls"), now: 0 } });
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denyWithReason") }));
    await userEvent.type(screen.getByRole("textbox", { name: i18n.t("approval.denyReasonLabel") }), "  not now  ");
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denySend") }));
    await waitFor(() => expect(sentOps(request)).toHaveLength(1));
    expect(sentOps(request)[0]).toMatchObject({ decision: "deny", reason: "not now" });
  });

  it("keeps the form and the typed reason when sending fails", async () => {
    vi.spyOn(daemon, "request").mockRejectedValue(new Error("down"));
    const onResolved = vi.fn();
    render(ApprovalCard, { props: { approval: approvalFor("ls"), now: 0, onResolved } });
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denyWithReason") }));
    await userEvent.type(screen.getByRole("textbox", { name: i18n.t("approval.denyReasonLabel") }), "wrong folder");
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denySend") }));
    expect(await screen.findByRole("alert")).toHaveTextContent(i18n.t("approval.failed"));
    expect(screen.getByRole("textbox", { name: i18n.t("approval.denyReasonLabel") })).toHaveValue("wrong folder");
    expect(screen.getByRole("button", { name: i18n.t("approval.denySend") })).toBeEnabled();
    expect(onResolved).not.toHaveBeenCalled();
  });

  it("cannot send a reason once the request has expired", async () => {
    const approval = approvalFor("ls");
    const { rerender } = render(ApprovalCard, { props: { approval, now: 0 } });
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denyWithReason") }));
    await userEvent.type(screen.getByRole("textbox", { name: i18n.t("approval.denyReasonLabel") }), "too late");
    await rerender({ approval, now: approval.expiresAt! });
    expect(screen.getByRole("button", { name: i18n.t("approval.denySend") })).toBeDisabled();
  });

  it("sends a long Arabic reason in full, and says when one is too long instead of failing", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    render(ApprovalCard, { props: { approval: approvalFor("ls"), now: 0 } });
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denyWithReason") }));
    const field = screen.getByRole("textbox", { name: i18n.t("approval.denyReasonLabel") });
    // An Arabic letter is two UTF-8 bytes: 1,000 of them are exactly what the daemon accepts.
    const full = "ل".repeat(1000);
    await userEvent.click(field);
    await userEvent.paste(`${full}ل`);
    expect(field).toHaveValue(`${full}ل`);
    expect(field).toHaveAccessibleDescription(i18n.t("approval.denyReasonTooLong", { over: 2 }));
    expect(screen.getByRole("button", { name: i18n.t("approval.denySend") })).toBeDisabled();

    await userEvent.keyboard("{Backspace}");
    expect(field).toHaveAccessibleDescription(i18n.t("approval.denyReasonRoom", { left: 0 }));
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.denySend") }));
    await waitFor(() => expect(sentOps(request)).toHaveLength(1));
    expect(sentOps(request)[0]).toMatchObject({ decision: "deny", reason: full });
  });
});

describe("a long command can be read in full (v0.1.40 gridcalc n=397)", () => {
  it("names the command box and lets the keyboard reach it to scroll", () => {
    commandOverflows();
    render(ApprovalCard, { props: { approval: approvalFor(LONG_COMMAND), now: 0 } });
    const box = screen.getByRole("region", { name: i18n.t("approval.commandLabel") });
    expect(box).toHaveAttribute("tabindex", "0");
    expect(box).toHaveTextContent("const step39 = await run(39);");
  });

  it("shows every line on request instead of a box capped at a few lines", async () => {
    commandOverflows();
    render(ApprovalCard, { props: { approval: approvalFor(LONG_COMMAND), now: 0 } });
    const box = screen.getByTestId("approval-detail");
    expect(box.style.maxHeight).not.toBe("");
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.showAllLines") }));
    expect(box.style.maxHeight).toBe("");
    // Nothing is hidden any more, so the box is no longer a scroll stop.
    expect(screen.queryByRole("region", { name: i18n.t("approval.commandLabel") })).toBeNull();
    expect(box).not.toHaveAttribute("tabindex");
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.showFewerLines") }));
    expect(box.style.maxHeight).not.toBe("");
    expect(screen.getByRole("region", { name: i18n.t("approval.commandLabel") })).toBe(box);
  });

  it("offers every line for one long line that wraps past the cap", () => {
    commandOverflows();
    render(ApprovalCard, { props: { approval: approvalFor(`echo ${"x".repeat(3000)}`), now: 0 } });
    expect(screen.getByRole("button", { name: i18n.t("approval.showAllLines") })).toBeInTheDocument();
  });

  it("re-measures when the box is resized, and stops watching once the card is gone", async () => {
    const watched = new Set<() => void>();
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(private readonly onResize: () => void) {}
        observe() {
          watched.add(this.onResize);
        }
        disconnect() {
          watched.delete(this.onResize);
        }
        unobserve() {}
      },
    );
    try {
      const view = render(ApprovalCard, { props: { approval: approvalFor(LONG_COMMAND), now: 0 } });
      expect(screen.queryByRole("button", { name: i18n.t("approval.showAllLines") })).toBeNull();
      // The card narrows: the same command now runs past the cap.
      commandOverflows();
      watched.forEach((resize) => resize());
      expect(await screen.findByRole("button", { name: i18n.t("approval.showAllLines") })).toBeInTheDocument();
      view.unmount();
      expect(watched.size).toBe(0);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("offers no extra button or tab stop for a command that fits", () => {
    render(ApprovalCard, { props: { approval: approvalFor("npm test"), now: 0 } });
    expect(screen.queryByRole("button", { name: i18n.t("approval.showAllLines") })).toBeNull();
    expect(screen.queryByRole("region", { name: i18n.t("approval.commandLabel") })).toBeNull();
    expect(screen.getByTestId("approval-detail")).not.toHaveAttribute("tabindex");
  });
});

describe("a failed tool step is not a call to act (v0.1.39 roombook n=16)", () => {
  const failed = { kind: "tool" as const, id: "x", turn: "t", callId: "c", name: "Bash", summary: "ls …", status: "error" as const, at: 0 };

  it.each(["en", "ar"] as const)("says the step failed, not that it needs attention (%s)", (locale) => {
    i18n.setLocale(locale);
    const line = formatToolStep(failed);
    expect(line).toBe(i18n.t("chat.tool.failed", { step: "Bash · ls …" }));
    expect(line).not.toContain(locale === "en" ? "needs attention" : "يحتاج إلى متابعة");
  });

  it("the English wording", () => {
    expect(formatToolStep(failed)).toBe("Bash · ls … · didn't work");
  });
});
