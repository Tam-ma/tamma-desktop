/**
 * Package install sites (TAM-174): Settings management card and blocked-host approval card.
 * Only the person's clicks send the Desktop-only ops; Tamma's own ports can never be selected.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { LawhDecision } from "../../ipc/types";
import { parseInstallHosts } from "../../settings/install-hosts";
import { daemon } from "../../stores/daemon.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";
import InstallHostsSetting from "../settings/InstallHostsSetting.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const ops = (request: { mock: { calls: unknown[][] } }) =>
  request.mock.calls
    .filter((c) => c[0] === "daemon_call")
    .map((c) => (c[1] as { op: Record<string, unknown> }).op);

describe("package install hosts", () => {
  it("parses the daemon list payload safely", () => {
    expect(
      parseInstallHosts({
        default_scope: "project",
        defaults: ["registry.npmjs.org", "pypi.org"],
        hosts: [
          {
            entry_id: "ih-1",
            scope: "project",
            project_id: "p1",
            host: "npm.corp.internal",
            port: 8443,
            granted_at: "2027-01-01T00:00:00Z",
            granted_by: "local-uid:1",
          },
        ],
      }),
    ).toEqual({
      defaultScope: "project",
      defaults: ["registry.npmjs.org", "pypi.org"],
      hosts: [
        {
          entryId: "ih-1",
          scope: "project",
          projectId: "p1",
          host: "npm.corp.internal",
          port: 8443,
          grantedAt: "2027-01-01T00:00:00Z",
          grantedBy: "local-uid:1",
        },
      ],
    });
    expect(parseInstallHosts(null)).toEqual({
      defaultScope: "project",
      defaults: [],
      hosts: [],
    });
  });

  it("Settings adds and removes package install sites with scope", async () => {
    daemon.state.projects = [
      { id: "p1", name: "App", path: "/tmp/app", scratch: false } as never,
    ];
    daemon.state.activeProjectId = "p1";

    let hosts: Record<string, unknown>[] = [];
    const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const op = (args as { op: Record<string, unknown> }).op;
      if (op["op"] === "governance_install_hosts_add") {
        hosts = [
          ...hosts,
          {
            entry_id: "ih-7",
            scope: op["scope"] ?? "project",
            project_id: op["scope"] === "computer" ? null : (op["project_id"] ?? "p1"),
            host: "npm.corp.internal",
            port: 8443,
            granted_at: "2027-01-01T00:00:00Z",
            granted_by: "local-uid:1",
          },
        ];
        return { entry_id: "ih-7" };
      }
      if (op["op"] === "governance_install_hosts_remove") {
        hosts = hosts.filter((h) => h["entry_id"] !== op["entry_id"]);
        return { removed: true };
      }
      return {
        default_scope: "project",
        defaults: ["registry.npmjs.org"],
        hosts,
      };
    });

    render(InstallHostsSetting);
    const input = await screen.findByTestId("install-hosts-new");
    await userEvent.type(input, "npm.corp.internal:8443");
    await userEvent.click(screen.getByTestId("install-hosts-add"));

    await waitFor(() => expect(screen.getByTestId("install-hosts-row")).toBeInTheDocument());
    expect(screen.getByTestId("install-hosts-row")).toHaveTextContent("npm.corp.internal:8443");

    await userEvent.click(screen.getByTestId("install-hosts-remove"));
    await waitFor(() => expect(screen.queryByTestId("install-hosts-row")).not.toBeInTheDocument());

    expect(ops(request)).toContainEqual({
      op: "governance_install_hosts_add",
      host: "npm.corp.internal:8443",
      scope: "project",
      project_id: "p1",
    });
    expect(ops(request)).toContainEqual({
      op: "governance_install_hosts_remove",
      entry_id: "ih-7",
    });
  });

  it("blocked-host card lets the person select sites to allow, disables Tamma ports, and offers run without protection second", async () => {
    const decision: LawhDecision = {
      id: "task-blocked-1",
      projectId: "p1",
      title: "Package install blocked from contacting 2 sites",
      summary: "Blocked summary",
      url: "",
      status: "pending",
      at: Date.now(),
      severity: "always_escalate",
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
      source: "task",
      taskKind: "action",
      subjectKind: "deps_install_blocked",
      taskRevision: 1,
      blockedInstallHosts: [
        {
          host: "npm.corp.internal",
          port: 8443,
          reason: "host_not_allowed",
          canAllow: true,
          requester: "npm/10.9.0",
        },
        {
          host: "127.0.0.1",
          port: 49111,
          reason: "tamma_port",
          canAllow: false,
          requester: "npm/10.9.0",
        },
      ],
      blockedInstallDefaultScope: "project",
      blockedInstallUpstreamProxy: false,
    };

    const answer = vi.spyOn(daemon, "answerDecision").mockResolvedValue({
      state: "committed",
      settled: true,
      decision: { ...decision, status: "decided", lockedOption: "accept" },
    });

    render(DecisionCard, { props: { decision } });
    expect(screen.getByTestId("blocked-install-hosts-card")).toBeInTheDocument();
    expect(screen.getByTestId("blocked-install-hosts-warning")).toBeInTheDocument();
    const checkboxes = screen.getAllByTestId("blocked-install-host-toggle") as HTMLInputElement[];
    expect(checkboxes).toHaveLength(2);
    expect(checkboxes[0]!.checked).toBe(true);
    expect(checkboxes[0]!.disabled).toBe(false);
    expect(checkboxes[1]!.checked).toBe(false);
    expect(checkboxes[1]!.disabled).toBe(true);

    // Primary button allows selected sites and retries inside the sandbox.
    await userEvent.click(screen.getByTestId("blocked-install-allow-retry"));
    await waitFor(() => expect(answer).toHaveBeenCalledTimes(1));
    expect(answer).toHaveBeenCalledWith("task-blocked-1", "accept", {
      allowInstallHosts: [
        { host: "npm.corp.internal", port: 8443, scope: "project" },
      ],
    });

    // Secondary button runs without protection.
    answer.mockClear();
    cleanup();
    render(DecisionCard, { props: { decision } });
    await userEvent.click(screen.getByTestId("blocked-install-run-unconfined"));
    await waitFor(() => expect(answer).toHaveBeenCalledTimes(1));
    expect(answer).toHaveBeenCalledWith("task-blocked-1", "accept", {
      runUnconfined: true,
    });
  });
});
