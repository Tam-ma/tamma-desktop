/**
 * H6 secret scan in Desktop: the approval card's "Allow and remember", the caller-info
 * card, and Settings → Automation → Sites and secrets. Only the person's clicks send the
 * `governance_hosts_*` ops.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { hostLabel, parseNetHosts } from "../../settings/net-hosts";
import { daemon } from "../../stores/daemon.svelte";
import { normalizeTurnPage } from "../../usage/provider-setup";
import ApprovalCard from "../canvas/ApprovalCard.svelte";
import CallerInfoCard from "../canvas/CallerInfoCard.svelte";
import NetHostsPanel from "../settings/NetHostsPanel.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  i18n.setLocale("en");
});

describe("secret scan hosts", () => {
  it("reads the card's host offer and caller-info events defensively", () => {
    const page = normalizeTurnPage({
      turn_id: "t1",
      events: [
        { seq: 4, event: { type: "net_caller_info", entry_ids: ["ci-1"], list: "warn", reason: "set_cookie", sites: 1 } },
        { seq: 5, event: { type: "net_caller_info", list: "bogus", reason: "auth_challenge", sites: 0 } },
      ],
      pending_approvals: [
        {
          request: { request_id: "r1", tool_name: "Bash", input: { command: "curl …" } },
          expires_at_ms: 120_000,
          net_grant: [
            { host: "API.Vendor.example", port: 8443 },
            { host: "bad host", port: null },
            { host: "ok.example", port: 70000 },
          ],
        },
        { request: { request_id: "r2", tool_name: "Bash", input: { command: "ls" } } },
      ],
    });
    expect(page.approvals[0]!.netGrant).toEqual([
      { host: "api.vendor.example", port: 8443 },
      { host: "ok.example", port: null },
    ]);
    expect(page.approvals[1]!.netGrant).toBeUndefined();
    expect(page.events[0]!.netCallerInfo).toEqual({ list: "warn", reason: "set_cookie", sites: 1 });
    // Anything but "block" reads as warn; the site count is at least one.
    expect(page.events[1]!.netCallerInfo).toEqual({ list: "warn", reason: "auth_challenge", sites: 1 });
  });

  it("parses the lists, reading anything unexpected as the stricter list", () => {
    const h = parseNetHosts({
      approved: [
        { entry_id: "ah-1", kind: "secret", host: "api.vendor.example", port: null, granted_at: "t" },
        { entry_id: "ah-2", kind: "lan", host: "nas.vendor.example", port: 5000 },
        { kind: "secret", host: "no-id.example" },
      ],
      listed: [
        { entry_id: "ci-1", host: "a.example", list: "warn", reason: "redirect", asks: 2 },
        { entry_id: "ci-2", host: "b.example", list: "allow", reason: "other" },
      ],
    });
    expect(h.approved.map(hostLabel)).toEqual(["api.vendor.example", "nas.vendor.example:5000"]);
    expect(h.listed.map((l) => [l.list, l.reason, l.asks])).toEqual([
      ["warn", "redirect", 2],
      ["block", "auth_challenge", 1],
    ]);
  });

  it("Allow and remember approves the host for the turn's project, then allows once", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    const onResolved = vi.fn();
    render(ApprovalCard, {
      props: {
        approval: { turnId: "t1", requestId: "r1", toolName: "Bash", summary: "curl", detail: "curl", expiresAt: null, netGrant: [{ host: "api.vendor.example", port: 8443 }] },
        now: 0,
        projectId: "p1",
        onResolved,
      },
    });
    await userEvent.click(screen.getByRole("button", { name: i18n.t("approval.remember", { host: "api.vendor.example:8443" }) }));
    await waitFor(() => expect(onResolved).toHaveBeenCalledWith("allow_once"));
    const ops = request.mock.calls.filter((c) => c[0] === "daemon_call").map((c) => (c[1] as { op: Record<string, unknown> }).op);
    expect(ops).toEqual([
      { op: "governance_hosts_grant", project_id: "p1", kind: "secret", host: "api.vendor.example", port: 8443, source_request_id: "r1" },
      { op: "provider_approval_respond", turn_id: "t1", request_id: "r1", decision: "allow_once" },
    ]);
  });

  it("a failed grant never allows the request", async () => {
    const request = vi.spyOn(daemon, "request").mockRejectedValue(new Error("refused"));
    const onResolved = vi.fn();
    render(ApprovalCard, {
      props: {
        approval: { turnId: "t1", requestId: "r1", toolName: "Bash", summary: "curl", detail: "curl", expiresAt: null, netGrant: [{ host: "api.vendor.example", port: null }] },
        now: 0,
        projectId: "p1",
        onResolved,
      },
    });
    await userEvent.click(screen.getByTestId("approval-remember"));
    await waitFor(() => expect(screen.getByRole("alert")).toBeInTheDocument());
    expect(onResolved).not.toHaveBeenCalled();
    const ops = request.mock.calls.map((c) => (c[1] as { op: Record<string, unknown> }).op["op"]);
    expect(ops).toEqual(["governance_hosts_grant"]);
  });

  it("no offer without a project or a host", () => {
    render(ApprovalCard, {
      props: { approval: { turnId: "t1", requestId: "r1", toolName: "Bash", summary: "", detail: "", expiresAt: null, netGrant: [{ host: "a.example", port: null }] }, now: 0 },
    });
    expect(screen.queryByTestId("approval-remember")).toBeNull();
    cleanup();
    render(ApprovalCard, { props: { approval: { turnId: "t1", requestId: "r1", toolName: "Bash", summary: "", detail: "", expiresAt: null }, now: 0, projectId: "p1" } });
    expect(screen.queryByTestId("approval-remember")).toBeNull();
  });

  it.each(["en", "ar"] as const)("the caller-info card says which list and why (%s)", async (locale) => {
    i18n.setLocale(locale);
    daemon.callerInfo = [{ id: "t1/4", projectId: "p1", list: "block", reason: "auth_challenge", sites: 1 }];
    render(CallerInfoCard, { props: { notice: daemon.callerInfo[0]! } });
    expect(screen.getByTestId("caller-info-card")).toHaveTextContent(i18n.t("callerInfo.title.block"));
    expect(screen.getByTestId("caller-info-body")).toHaveTextContent(
      i18n.t("callerInfo.body.block", { reason: i18n.t("netHosts.reason.auth_challenge") }),
    );
    await userEvent.click(screen.getByTestId("caller-info-dismiss"));
    expect(daemon.callerInfo).toEqual([]);
  });

  it("Settings lists, revokes and clears a project's sites", async () => {
    daemon.state.projects = [{ id: "p1", name: "Shop" } as (typeof daemon.state.projects)[number]];
    const lists = {
      approved: [
        { entry_id: "ah-1", kind: "secret", host: "api.vendor.example", port: null },
        { entry_id: "ah-2", kind: "lan", host: "server.local", port: 8080 },
      ],
      listed: [{ entry_id: "ci-1", host: "login.vendor.example", list: "block", reason: "auth_challenge", asks: 3 }],
    };
    const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const op = (args as { op: { op: string } }).op;
      return op.op === "governance_hosts_list" ? lists : {};
    });
    render(NetHostsPanel);
    expect(await screen.findByText("api.vendor.example")).toBeInTheDocument();
    expect(screen.queryByText("server.local:8080")).not.toBeInTheDocument();
    expect(screen.getByTestId("net-hosts-list")).toHaveTextContent(i18n.t("netHosts.list.block"));
    await userEvent.click(screen.getByRole("button", { name: i18n.t("netHosts.revokeFor", { host: "api.vendor.example" }) }));
    await userEvent.click(screen.getByRole("button", { name: i18n.t("netHosts.clearFor", { host: "login.vendor.example" }) }));
    await userEvent.type(screen.getByTestId("net-hosts-new"), "Hooks.Vendor.example");
    await userEvent.click(screen.getByTestId("net-hosts-add"));
    await waitFor(() => {
      const ops = request.mock.calls.map((c) => (c[1] as { op: Record<string, unknown> }).op).filter((o) => o["op"] !== "governance_hosts_list");
      expect(ops).toEqual([
        { op: "governance_hosts_revoke", project_id: "p1", entry_id: "ah-1" },
        { op: "governance_hosts_clear", project_id: "p1", entry_id: "ci-1" },
        { op: "governance_hosts_grant", project_id: "p1", kind: "secret", host: "hooks.vendor.example" },
      ]);
    });
  });
});
