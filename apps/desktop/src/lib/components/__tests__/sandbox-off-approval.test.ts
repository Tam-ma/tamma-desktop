/**
 * Tamma never honours `dangerouslyDisableSandbox` (the driver strips it unconditionally and the
 * OS sandbox stays on). If a command carrying the flag still asks for its own reason, the card
 * renders as an ordinary approval card—never a false "Run this command without the sandbox" ask
 * (TAM-96).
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
        request: { request_id: "flagged", tool_name: "Bash", input: { command: "frobnicate --all", dangerouslyDisableSandbox: true } },
        expires_at_ms: 120_000,
        net_grant: [{ host: "api.vendor.example", port: null }],
      },
      { request: { request_id: "plain", tool_name: "Bash", input: { command: "frobnicate --all" } }, expires_at_ms: 120_000 },
    ],
  });

describe("unhonoured sandbox-off approval card (TAM-96)", () => {
  it.each(["en", "ar"] as const)("renders a flagged request as an ordinary approval card (%s)", (locale) => {
    i18n.setLocale(locale);
    render(ApprovalCard, { props: { approval: page().approvals[0]!, now: 0, projectId: "p1" } });
    const card = screen.getByTestId("approval-card");
    expect(card).not.toHaveAttribute("data-approval-action");
    expect(screen.getByText(i18n.t("approval.title", { tool: "Bash" }))).toBeInTheDocument();
    expect(screen.queryByTestId("approval-sandbox-off")).toBeNull();
    expect(screen.getByTestId("approval-approve")).toHaveTextContent(i18n.t("approval.allowOnce"));
    expect(screen.getByTestId("approval-remember")).toBeInTheDocument();
  });

  it("allowing answers allow_once as for any ordinary card", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    const onResolved = vi.fn();
    render(ApprovalCard, { props: { approval: page().approvals[0]!, now: 0, projectId: "p1", onResolved } });
    await userEvent.click(screen.getByTestId("approval-approve"));
    await waitFor(() => expect(onResolved).toHaveBeenCalledWith("allow_once"));
    const ops = request.mock.calls.filter((c) => c[0] === "daemon_call").map((c) => (c[1] as { op: Record<string, unknown> }).op);
    expect(ops).toEqual([{ op: "provider_approval_respond", turn_id: "t1", request_id: "flagged", decision: "allow_once" }]);
  });

  it("an ordinary command keeps the ordinary card", () => {
    render(ApprovalCard, { props: { approval: page().approvals[1]!, now: 0 } });
    expect(screen.getByText(i18n.t("approval.title", { tool: "Bash" }))).toBeInTheDocument();
    expect(screen.getByRole("button", { name: i18n.t("approval.allowOnce") })).toBeInTheDocument();
    expect(screen.queryByTestId("approval-sandbox-off")).toBeNull();
    expect(screen.queryByTestId("approval-no-sandbox")).toBeNull();
    expect(screen.getByTestId("approval-card")).not.toHaveAttribute("data-approval-action");
  });

  it.each([
    ["en", "unsupported_os"],
    ["en", "startup_failed"],
    ["en", "tool_unsupported"],
    ["en", "turn_setup_failed"],
    ["ar", "unsupported_os"],
    ["ar", "startup_failed"],
    ["ar", "tool_unsupported"],
    ["ar", "turn_setup_failed"],
  ] as const)("shows a plain no-sandbox line on shell approvals (%s, %s)", (locale, reason) => {
    i18n.setLocale(locale);
    const p = normalizeTurnPage({
      turn_id: "t-nosb",
      pending_approvals: [
        {
          request: { request_id: "r-sh", tool_name: "Bash", input: { command: "echo ok" } },
          expires_at_ms: 120_000,
          no_sandbox_reason: reason,
        },
      ],
    });
    render(ApprovalCard, { props: { approval: p.approvals[0]!, now: 0 } });
    const line = screen.getByTestId("approval-no-sandbox");
    expect(line).toHaveAttribute("data-no-sandbox-reason", reason);
    expect(line).toHaveTextContent(i18n.t(`approval.noSandbox.${reason}`));
  });
});
