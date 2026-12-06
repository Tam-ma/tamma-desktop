/**
 * Local test servers (`net.listen.local`) in Desktop: the once-per-run card for the confirmed
 * test command, and the Settings off switch. Only the person's clicks send the ops.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { parseLocalServer } from "../../settings/local-server";
import { daemon } from "../../stores/daemon.svelte";
import { normalizeTurnPage } from "../../usage/provider-setup";
import ApprovalCard from "../canvas/ApprovalCard.svelte";
import LocalServerSetting from "../settings/LocalServerSetting.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  i18n.setLocale("en");
  i18n.setExperimental([]);
});

const ops = (request: { mock: { calls: unknown[][] } }) =>
  request.mock.calls.filter((c) => c[0] === "daemon_call").map((c) => (c[1] as { op: Record<string, unknown> }).op);

describe("local test servers", () => {
  it("reads the card's flag only from the daemon, never on a sandbox-off request", () => {
    const page = normalizeTurnPage({
      turn_id: "t1",
      events: [],
      pending_approvals: [
        { request: { request_id: "r1", tool_name: "Bash", input: { command: "npm test" } }, local_server: true },
        { request: { request_id: "r2", tool_name: "Bash", input: { command: "npm test", local_server: true } } },
        { request: { request_id: "r3", tool_name: "Bash", input: { command: "x", dangerouslyDisableSandbox: true } }, local_server: true },
      ],
    });
    expect(page.approvals.map((a) => a.localServer)).toEqual([true, undefined, undefined]);
    expect(page.approvals[2]!.sandboxOff).toBe(true);
  });

  it("the card says what is allowed, the exposure, and that the answer holds for the run", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    const onResolved = vi.fn();
    render(ApprovalCard, {
      props: {
        approval: { turnId: "t1", requestId: "r1", toolName: "Bash", summary: "npm test", detail: "npm test", expiresAt: null, localServer: true, netGrant: [{ host: "api.vendor.example", port: null }] },
        now: 0,
        projectId: "p1",
        onResolved,
      },
    });
    const card = screen.getByTestId("approval-card");
    expect(card).toHaveAttribute("data-approval-action", "net.listen.local");
    expect(card).toHaveTextContent(i18n.t("approval.localServer.title"));
    const body = screen.getByTestId("approval-local-server");
    expect(body).toHaveTextContent(i18n.t("approval.localServer.allows"));
    expect(body).toHaveTextContent(i18n.t("approval.localServer.exposure"));
    expect(body).toHaveTextContent(i18n.t("approval.localServer.holds"));
    // No "Allow and remember": the grant is for this run only.
    expect(screen.queryByTestId("approval-remember")).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.localServer.allow") }));
    await waitFor(() => expect(onResolved).toHaveBeenCalledWith("allow_once"));
    expect(ops(request)).toEqual([{ op: "provider_approval_respond", turn_id: "t1", request_id: "r1", decision: "allow_once" }]);
  });

  it("the card's text is translated", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(ApprovalCard, {
      props: { approval: { turnId: "t1", requestId: "r1", toolName: "Bash", summary: "npm test", detail: "npm test", expiresAt: null, localServer: true }, now: 0 },
    });
    expect(screen.getByTestId("approval-card")).toHaveTextContent("السماح للاختبارات بتشغيل خادم محلي");
  });

  it("parses the setting, reading anything unexpected as off and unsupported", () => {
    expect(parseLocalServer({ enabled: true, reach: "host_loopback" })).toEqual({ enabled: true, reach: "host_loopback" });
    expect(parseLocalServer({ enabled: false, reach: "private" })).toEqual({ enabled: false, reach: "private" });
    expect(parseLocalServer({ enabled: "yes", reach: "none" })).toEqual({ enabled: false, reach: "unsupported" });
    expect(parseLocalServer(null)).toEqual({ enabled: false, reach: "unsupported" });
  });

  it("Settings turns local test servers off and on", async () => {
    let enabled = true;
    const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const op = (args as { op: { op: string; enabled?: boolean } }).op;
      if (op.op === "sandbox_local_server_set") enabled = op.enabled === true;
      return { enabled, reach: "host_loopback" };
    });
    render(LocalServerSetting);
    const toggle = await screen.findByTestId("local-server-toggle");
    await waitFor(() => expect(toggle).toBeChecked());
    expect(screen.getByTestId("settings-local-server")).toHaveTextContent(i18n.t("localServer.exposure"));
    await userEvent.click(toggle);
    await waitFor(() => expect(toggle).not.toBeChecked());
    await userEvent.click(toggle);
    await waitFor(() => expect(toggle).toBeChecked());
    expect(ops(request)).toEqual([
      { op: "sandbox_local_server_get" },
      { op: "sandbox_local_server_set", enabled: false },
      { op: "sandbox_local_server_set", enabled: true },
    ]);
  });

  it("Settings says when this computer has nothing to turn on", async () => {
    vi.spyOn(daemon, "request").mockResolvedValue({ enabled: true, reach: "private" });
    render(LocalServerSetting);
    expect(await screen.findByTestId("local-server-private")).toHaveTextContent(i18n.t("localServer.private"));
    expect(screen.queryByTestId("local-server-toggle")).not.toBeInTheDocument();
    cleanup();
    vi.spyOn(daemon, "request").mockResolvedValue({ enabled: true, reach: "none" });
    render(LocalServerSetting);
    expect(await screen.findByTestId("local-server-unsupported")).toHaveTextContent(i18n.t("localServer.unsupported"));
  });
});
