/**
 * A request to run a command without the sandbox (Claude Code's
 * `dangerouslyDisableSandbox: true`) is its own action on the approval card: its own
 * heading, what turning the sandbox off would allow, that Tamma keeps its sandbox on, and a
 * button that says what allowing does. It never looks like an ordinary "Allow once" and
 * never offers to remember anything.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { normalizeTurnPage } from "../../usage/provider-setup";
import ApprovalCard from "../canvas/ApprovalCard.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  i18n.setLocale("en");
});

const page = () =>
  normalizeTurnPage({
    turn_id: "t1",
    pending_approvals: [
      {
        request: { request_id: "off", tool_name: "Bash", input: { command: "npm run lint", dangerouslyDisableSandbox: true } },
        expires_at_ms: 120_000,
        sandbox_off: true,
        net_grant: [{ host: "api.vendor.example", port: null }],
      },
      // Marked only by the request itself: the card still words it as turning the sandbox off.
      { request: { request_id: "flag-only", tool_name: "Bash", input: { command: "ls", dangerouslyDisableSandbox: true } }, expires_at_ms: 120_000 },
      { request: { request_id: "plain", tool_name: "Bash", input: { command: "npm run lint" } }, expires_at_ms: 120_000 },
      { request: { request_id: "false", tool_name: "Bash", input: { command: "ls", dangerouslyDisableSandbox: false } }, expires_at_ms: 120_000 },
    ],
  });

describe("sandbox-off approval card", () => {
  it("reads the sandbox-off mark from the daemon or the request, and nothing else", () => {
    const approvals = page().approvals;
    expect(approvals.map((a) => a.sandboxOff ?? false)).toEqual([true, true, false, false]);
  });

  it.each(["en", "ar"] as const)("words turning the sandbox off as its own action (%s)", (locale) => {
    i18n.setLocale(locale);
    render(ApprovalCard, { props: { approval: page().approvals[0]!, now: 0, projectId: "p1" } });
    const card = screen.getByTestId("approval-card");
    expect(card).toHaveAttribute("data-approval-action", "shell.run.unsandboxed");
    expect(screen.getByText(i18n.t("approval.sandboxOff.title"))).toBeInTheDocument();
    expect(screen.queryByText(i18n.t("approval.title", { tool: "Bash" }))).toBeNull();
    const notice = screen.getByTestId("approval-sandbox-off");
    expect(notice).toHaveTextContent(i18n.t("approval.sandboxOff.risk"));
    expect(notice).toHaveTextContent(i18n.t("approval.sandboxOff.kept"));
    // The button says what allowing does; there is no ordinary "Allow once" and no offer to
    // remember a host from this card.
    expect(screen.getByTestId("approval-approve")).toHaveTextContent(i18n.t("approval.sandboxOff.allow"));
    expect(screen.queryByRole("button", { name: i18n.t("approval.allowOnce") })).toBeNull();
    expect(screen.queryByTestId("approval-remember")).toBeNull();
  });

  it("the copy says the command could reach outside the project and that the sandbox stays on", () => {
    expect(i18n.t("approval.sandboxOff.title")).toBe("Run this command without the sandbox");
    expect(i18n.t("approval.sandboxOff.risk")).toContain("read and change files outside the project");
    expect(i18n.t("approval.sandboxOff.kept")).toContain("doesn't turn the sandbox off");
    expect(i18n.t("approval.sandboxOff.allow")).not.toBe(i18n.t("approval.allowOnce"));
  });

  it("allowing answers once: there is no standing choice", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    const onResolved = vi.fn();
    render(ApprovalCard, { props: { approval: page().approvals[0]!, now: 0, projectId: "p1", onResolved } });
    await userEvent.click(screen.getByTestId("approval-approve"));
    await waitFor(() => expect(onResolved).toHaveBeenCalledWith("allow_once"));
    const ops = request.mock.calls.filter((c) => c[0] === "daemon_call").map((c) => (c[1] as { op: Record<string, unknown> }).op);
    expect(ops).toEqual([{ op: "provider_approval_respond", turn_id: "t1", request_id: "off", decision: "allow_once" }]);
  });

  it("an ordinary command keeps the ordinary card", () => {
    render(ApprovalCard, { props: { approval: page().approvals[2]!, now: 0 } });
    expect(screen.getByText(i18n.t("approval.title", { tool: "Bash" }))).toBeInTheDocument();
    expect(screen.getByRole("button", { name: i18n.t("approval.allowOnce") })).toBeInTheDocument();
    expect(screen.queryByTestId("approval-sandbox-off")).toBeNull();
    expect(screen.getByTestId("approval-card")).not.toHaveAttribute("data-approval-action");
  });
});
