/**
 * Package install sites (TAM-174): Settings management card and blocked-host approval card.
 * Only the person's clicks send the Desktop-only ops; Tamma's own ports can never be selected.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { LawhDecision } from "../../ipc/types";
import { handleEffect } from "../../app-effects";
import { parseInstallHosts } from "../../settings/install-hosts";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";
import InstallHostsSetting from "../settings/InstallHostsSetting.svelte";

afterEach(() => {
  cleanup();
  ui.notice = null;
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
            allow_private: true,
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
          allowPrivate: true,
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

  it("Settings names the project, defaults allow_private off, and supports explicit private opt-in", async () => {
    daemon.state.projects = [
      { id: "p1", name: "Billing App", path: "/tmp/app", scratch: false } as never,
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
            allow_private: op["allow_private"] === true,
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
    const allowPrivateBox = screen.getByTestId("install-hosts-allow-private") as HTMLInputElement;
    expect(allowPrivateBox.checked).toBe(false);
    expect(screen.getByTestId("install-hosts-scope")).toHaveTextContent("Billing App");

    await userEvent.type(input, "npm.corp.internal:8443");
    await userEvent.click(allowPrivateBox);
    await userEvent.click(screen.getByTestId("install-hosts-add"));

    await waitFor(() => expect(screen.getByTestId("install-hosts-row")).toBeInTheDocument());
    expect(screen.getByTestId("install-hosts-row")).toHaveTextContent("npm.corp.internal:8443");
    expect(screen.getByTestId("install-hosts-row")).toHaveTextContent("Billing App");
    expect(screen.getByTestId("install-hosts-private-badge")).toBeInTheDocument();

    await userEvent.click(screen.getByTestId("install-hosts-remove"));
    await waitFor(() => expect(screen.queryByTestId("install-hosts-row")).not.toBeInTheDocument());

    expect(ops(request)).toContainEqual({
      op: "governance_install_hosts_add",
      host: "npm.corp.internal:8443",
      scope: "project",
      project_id: "p1",
      allow_private: true,
    });
    expect(ops(request)).toContainEqual({
      op: "governance_install_hosts_remove",
      entry_id: "ih-7",
    });
  });

  it("blocked-host card starts sites unticked with labeled checkboxes, disables unallowable sites, and labels Skip the install", async () => {
    const decision: LawhDecision = {
      id: "task-blocked-1",
      projectId: "p1",
      title: "Package install blocked from contacting 3 sites",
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
          host: "169.254.169.254",
          port: 80,
          reason: "unallowable_address",
          canAllow: false,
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

    const view = render(DecisionCard, { props: { decision } });
    expect(screen.getByTestId("blocked-install-hosts-card")).toBeInTheDocument();
    expect(screen.getByTestId("blocked-install-hosts-warning")).toBeInTheDocument();
    expect(screen.getByTestId("blocked-install-decline")).toHaveTextContent("Skip the install");

    // All blocked sites start unticked and each checkbox has an accessible label naming its host.
    const checkboxes = screen.getAllByTestId("blocked-install-host-toggle") as HTMLInputElement[];
    expect(checkboxes).toHaveLength(3);
    expect(checkboxes[0]!.checked).toBe(false);
    expect(checkboxes[0]!.disabled).toBe(false);
    expect(checkboxes[1]!.checked).toBe(false);
    expect(checkboxes[1]!.disabled).toBe(true);
    expect(checkboxes[2]!.checked).toBe(false);
    expect(checkboxes[2]!.disabled).toBe(true);
    expect(screen.getByRole("checkbox", { name: /npm\.corp\.internal:8443/i })).toBeInTheDocument();

    // Primary button stays disabled until the person ticks at least one site.
    const allowBtn = screen.getByTestId("blocked-install-allow-retry") as HTMLButtonElement;
    expect(allowBtn.disabled).toBe(true);
    await userEvent.click(checkboxes[0]!);
    expect(allowBtn.disabled).toBe(false);

    // Rerendering with updated card text and the SAME site list must preserve the person's ticks.
    await view.rerender({ decision: { ...decision, summary: "Updated blocked summary text" } });
    expect((screen.getAllByTestId("blocked-install-host-toggle")[0] as HTMLInputElement).checked).toBe(true);

    // Primary button allows selected sites and retries inside the sandbox.
    await userEvent.click(allowBtn);
    await waitFor(() => expect(answer).toHaveBeenCalledTimes(1));
    expect(answer).toHaveBeenCalledWith("task-blocked-1", "accept", {
      allowInstallHosts: [
        { host: "npm.corp.internal", port: 8443, scope: "project" },
      ],
    });

    // Changing the blocked site list must reset selections back to unticked.
    await view.rerender({
      decision: {
        ...decision,
        blockedInstallHosts: [
          ...(decision.blockedInstallHosts ?? []),
          {
            host: "pypi.corp.internal",
            port: 443,
            reason: "host_not_allowed",
            canAllow: true,
          },
        ],
      },
    });
    const afterSiteChange = screen.getAllByTestId("blocked-install-host-toggle") as HTMLInputElement[];
    expect(afterSiteChange.every((cb) => !cb.checked)).toBe(true);

    // Secondary button routes to the unconfined confirmation card.
    answer.mockClear();
    cleanup();
    render(DecisionCard, { props: { decision } });
    await userEvent.click(screen.getByTestId("blocked-install-run-unconfined"));
    await waitFor(() => expect(answer).toHaveBeenCalledTimes(1));
    expect(answer).toHaveBeenCalledWith("task-blocked-1", "accept", {
      runUnconfined: true,
    });
  });

  it("surfaces a quiet info notice (not a question) when an install succeeds with blocked optional sites", () => {
    const state = initialDaemonState();
    const effects: Effect[] = [];
    applyStoredEvents(
      state,
      [
        {
          seq: "10",
          event_id: "ev-setup-1",
          type: "WORKTREE.SETUP.RESULT",
          schema_version: 1,
          recorded_at: "2027-01-01T00:00:00Z",
          correlation_id: "corr-setup-1",
          payload: {
            worktree_id: "wt-1",
            status: "no-script",
            deps: "installed",
            ecosystem: "npm",
            outcome: "ready",
            blocked_hosts_count: 2,
          },
          tags: [],
        },
      ],
      false,
      effects,
      false,
    );
    expect(effects).toContainEqual({ type: "install_hosts.optional_blocked", count: 2 });
    for (const effect of effects) handleEffect(effect, daemon, ui);
    expect(ui.notice).toMatchObject({
      level: "info",
      message: expect.stringContaining("2"),
    });
    expect(ui.notice?.action).toBeDefined();
  });
});
