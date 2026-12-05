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

  it.each(["en", "ar"] as const)("has the reason wording in %s", (locale) => {
    i18n.setLocale(locale);
    for (const key of ["approval.denyWithReason", "approval.denyReasonLabel", "approval.denySend", "approval.denyReasonCancel"] as const) {
      expect(i18n.t(key)).not.toBe(key);
    }
  });
});

describe("a long command can be read in full (v0.1.40 gridcalc n=397)", () => {
  it("names the command box and lets the keyboard reach it to scroll", () => {
    render(ApprovalCard, { props: { approval: approvalFor(LONG_COMMAND), now: 0 } });
    const box = screen.getByRole("region", { name: i18n.t("approval.commandLabel") });
    expect(box).toHaveAttribute("tabindex", "0");
    expect(box).toHaveTextContent("const step39 = await run(39);");
  });

  it("shows every line on request instead of a box capped at a few lines", async () => {
    render(ApprovalCard, { props: { approval: approvalFor(LONG_COMMAND), now: 0 } });
    const box = screen.getByTestId("approval-detail");
    expect(box.className).toContain("max-h-48");
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.showAllLines") }));
    expect(screen.getByTestId("approval-detail").className).not.toContain("max-h-48");
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.showFewerLines") }));
    expect(screen.getByTestId("approval-detail").className).toContain("max-h-48");
  });

  it("offers no extra button for a short command", () => {
    render(ApprovalCard, { props: { approval: approvalFor("npm test"), now: 0 } });
    expect(screen.queryByRole("button", { name: i18n.t("approval.showAllLines") })).toBeNull();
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
