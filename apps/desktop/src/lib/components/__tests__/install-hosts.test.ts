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
import { i18n } from "../../i18n/i18n.svelte";
import { normalizeWorktrees } from "../../inspect/pr";
import { TransportError } from "../../ipc/transport";
import DecisionCard from "../lawh/DecisionCard.svelte";
import ThreadBlockedInstallNotice from "../dock/ThreadBlockedInstallNotice.svelte";
import InstallHostsSetting from "../settings/InstallHostsSetting.svelte";

afterEach(() => {
  cleanup();
  ui.notice = null;
  ui.dismissedBlockedInstallKeys = {};
  i18n.setExperimental([]);
  i18n.setLocale("en");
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

describe("standalone thread blocked install notice", () => {
  const worktreeFixture = (overrides: Record<string, unknown> = {}) => ({
    worktree_id: "wt-thread-1",
    branch: "refs/heads/tamma/thr-1",
    generation: 1,
    ownership_state: "active",
    project_id: "proj-1",
    thread_id: "thr-1",
    run_id: null,
    workflow_id: "thr-1",
    deps: {
      outcome: "failed",
      blocked_hosts: [
        {
          host: "packages.vendor.example",
          port: 443,
          reason: "host_not_allowed",
          requester: "npm/10.9.0",
        },
      ],
      upstream_proxy_detected: false,
    },
    ...overrides,
  });

  it("treats unknown or missing blocked host reasons as not allowable", () => {
    const [wt] = normalizeWorktrees({
      worktrees: [
        worktreeFixture({
          deps: {
            outcome: "failed",
            blocked_hosts: [
              { host: "missing-reason.example", port: 443 },
              { host: "future-reason.example", port: 443, reason: "some_future_reason" },
              { host: "ok.example", port: 443, reason: "host_not_allowed" },
            ],
          },
        }),
      ],
    });
    expect(wt?.deps?.blockedHosts).toEqual([
      { host: "missing-reason.example", port: 443, reason: "unallowable_address", canAllow: false },
      { host: "future-reason.example", port: 443, reason: "unallowable_address", canAllow: false },
      { host: "ok.example", port: 443, reason: "host_not_allowed", canAllow: true },
    ]);
  });

  it("requires ticking sites, keeps Not now across thread switches until restart or site change, updates on new site, and clears on success", async () => {
    daemon.connection = { ...daemon.connection, phase: "connected" };
    daemon.state.lastSeq = "0";
    daemon.state.worktreeSetupRevision = 0;
    let currentWorktree = worktreeFixture({
      deps: {
        outcome: "failed",
        blocked_hosts: [
          {
            host: "packages.vendor.example",
            port: 443,
            reason: "host_not_allowed",
            requester: "npm/10.9.0",
          },
          {
            host: "other.vendor.example",
            port: 443,
            reason: "host_not_allowed",
          },
        ],
        upstream_proxy_detected: false,
      },
    });

    const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, payload) => {
      const op = (payload as { op: Record<string, unknown> }).op;
      if (op["op"] === "worktree_list") return { worktrees: [currentWorktree] };
      if (op["op"] === "worktree_deps_retry") return { deps: { outcome: "pending" } };
      return {};
    });

    // 1. Shown with exact host:port, requester, reason; sites start unticked and button is disabled.
    render(ThreadBlockedInstallNotice, { props: { threadId: "thr-1", projectId: "proj-1" } });
    await waitFor(() => expect(screen.getByTestId("thread-blocked-install-notice")).toBeTruthy());
    expect(screen.getByTestId("thread-blocked-install-notice").textContent).toContain("packages.vendor.example:443");
    expect(screen.getByTestId("thread-blocked-install-notice").textContent).toContain("npm/10.9.0");
    const toggles = screen.getAllByTestId("thread-blocked-host-toggle") as HTMLInputElement[];
    expect(toggles).toHaveLength(2);
    expect(toggles.every((cb) => !cb.checked)).toBe(true);
    const allowBtn = screen.getByTestId("thread-blocked-allow-retry") as HTMLButtonElement;
    expect(allowBtn.disabled).toBe(true);

    // 2. Clicking "Not now" survives switching threads (unmount + remount in same app session).
    await userEvent.click(screen.getByTestId("thread-blocked-not-now"));
    await waitFor(() => expect(screen.queryByTestId("thread-blocked-install-notice")).toBeNull());
    cleanup();
    render(ThreadBlockedInstallNotice, { props: { threadId: "thr-1", projectId: "proj-1" } });
    await waitFor(() => expect(request).toHaveBeenCalled());
    expect(screen.queryByTestId("thread-blocked-install-notice")).toBeNull();

    // 3. Kept after app restart (in-memory ui.dismissedBlockedInstallKeys starts fresh).
    cleanup();
    ui.dismissedBlockedInstallKeys = {};
    render(ThreadBlockedInstallNotice, { props: { threadId: "thr-1", projectId: "proj-1" } });
    await waitFor(() => expect(screen.getByTestId("thread-blocked-install-notice")).toBeTruthy());

    // 4. Ticking only ONE site enables Allow and sends ONLY that ticked site inside worktree_deps_retry.
    request.mockClear();
    const firstToggle = screen.getAllByTestId("thread-blocked-host-toggle")[0] as HTMLInputElement;
    await userEvent.click(firstToggle);
    expect((screen.getByTestId("thread-blocked-allow-retry") as HTMLButtonElement).disabled).toBe(false);
    await userEvent.click(screen.getByTestId("thread-blocked-allow-retry"));
    await waitFor(() =>
      expect(ops(request)).toContainEqual({
        op: "worktree_deps_retry",
        worktree_id: "wt-thread-1",
        allow_hosts: [{ host: "packages.vendor.example", port: 443 }],
      }),
    );
    // Must NEVER call governance_install_hosts_add directly from the notice.
    expect(ops(request).some((o) => o["op"] === "governance_install_hosts_add")).toBe(false);

    // 5. Retry hits a NEW blocked site -> WORKTREE.SETUP.RESULT bumps revision and notice updates (even if earlier set was dismissed).
    await userEvent.click(screen.getByTestId("thread-blocked-not-now"));
    await waitFor(() => expect(screen.queryByTestId("thread-blocked-install-notice")).toBeNull());
    currentWorktree = worktreeFixture({
      deps: {
        outcome: "failed",
        blocked_hosts: [
          { host: "binaries.vendor.example", port: 8443, reason: "host_not_allowed" },
        ],
        upstream_proxy_detected: false,
      },
    });
    const effects: Effect[] = [];
    applyStoredEvents(
      daemon.state,
      [
        {
          seq: "99",
          event_id: "ev-setup-new-block",
          type: "WORKTREE.SETUP.RESULT",
          schema_version: 1,
          recorded_at: "2027-01-02T00:00:00Z",
          correlation_id: "corr-2",
          payload: {
            worktree_id: "wt-thread-1",
            status: "no-script",
            deps: "none",
            ecosystem: "npm",
            outcome: "failed",
            blocked_hosts_count: 1,
          },
          tags: [],
        },
      ],
      false,
      effects,
      false,
    );
    await waitFor(() =>
      expect(screen.getByTestId("thread-blocked-install-notice").textContent).toContain("binaries.vendor.example:8443"),
    );

    // 6. Once an install succeeds, WORKTREE.SETUP.RESULT clears the notice.
    currentWorktree = worktreeFixture({
      deps: {
        outcome: "ready",
        blocked_hosts: [],
        upstream_proxy_detected: false,
      },
    });
    applyStoredEvents(
      daemon.state,
      [
        {
          seq: "100",
          event_id: "ev-setup-ready",
          type: "WORKTREE.SETUP.RESULT",
          schema_version: 1,
          recorded_at: "2027-01-02T00:01:00Z",
          correlation_id: "corr-3",
          payload: {
            worktree_id: "wt-thread-1",
            status: "no-script",
            deps: "installed",
            ecosystem: "npm",
            outcome: "ready",
          },
          tags: [],
        },
      ],
      false,
      effects,
      false,
    );
    await waitFor(() => expect(screen.queryByTestId("thread-blocked-install-notice")).toBeNull());
  });

  it("shows plain EN and AR refusals: approval saves nothing and keeps ticks; partial save and start failure report saved sites", async () => {
    daemon.connection = { ...daemon.connection, phase: "connected" };
    let nextErr = new TransportError("DEPS.APPROVAL_REQUIRED", "approval required", {
      hosts_saved: false,
      action_id: "deps.install.scripts",
    });
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, payload) => {
      const op = (payload as { op: Record<string, unknown> }).op;
      if (op["op"] === "worktree_list") return { worktrees: [worktreeFixture()] };
      if (op["op"] === "worktree_deps_retry") throw nextErr;
      return {};
    });

    render(ThreadBlockedInstallNotice, { props: { threadId: "thr-1", projectId: "proj-1" } });
    await waitFor(() => expect(screen.getByTestId("thread-blocked-install-notice")).toBeTruthy());
    const toggle = screen.getByTestId("thread-blocked-host-toggle") as HTMLInputElement;
    await userEvent.click(toggle);
    expect(toggle.checked).toBe(true);

    // 1. Approval required: nothing saved, message says no sites were saved, ticks stay checked.
    await userEvent.click(screen.getByTestId("thread-blocked-allow-retry"));
    await waitFor(() => expect(screen.getByTestId("thread-blocked-error")).toBeTruthy());
    const approvalEn = screen.getByTestId("thread-blocked-error").textContent ?? "";
    expect(approvalEn).toContain("package scripts");
    expect(approvalEn).toContain("No sites were saved.");
    expect(approvalEn).not.toContain("Your chosen sites were saved");
    expect(toggle.checked).toBe(true);

    // 2. Partial save failure: reports some chosen sites were saved and keeps ticks.
    nextErr = new TransportError("DEPS.HOST_SAVE_FAILED", "save failed", { hosts_saved: true });
    await userEvent.click(screen.getByTestId("thread-blocked-allow-retry"));
    await waitFor(() =>
      expect(screen.getByTestId("thread-blocked-error").textContent).toContain(
        "Some of your chosen sites were saved before the error",
      ),
    );
    expect(toggle.checked).toBe(true);

    // 3. Start failure after save: reports chosen sites were saved (EN and AR).
    nextErr = new TransportError("DEPS.START_FAILED", "start failed", { hosts_saved: true });
    await userEvent.click(screen.getByTestId("thread-blocked-allow-retry"));
    await waitFor(() =>
      expect(screen.getByTestId("thread-blocked-error").textContent).toContain(
        "Your chosen sites were saved, but the install did not start.",
      ),
    );

    // Arabic copy renders cleanly for both partial save and start failure.
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    await userEvent.click(screen.getByTestId("thread-blocked-allow-retry"));
    await waitFor(() =>
      expect(screen.getByTestId("thread-blocked-error").textContent).toContain("تم حفظ المواقع"),
    );
    nextErr = new TransportError("DEPS.HOST_SAVE_FAILED", "save failed", { hosts_saved: true });
    await userEvent.click(screen.getByTestId("thread-blocked-allow-retry"));
    await waitFor(() =>
      expect(screen.getByTestId("thread-blocked-error").textContent).toContain("تم حفظ بعض المواقع"),
    );
  });

  it("shows internal/private addresses with their reason and NO Allow button (EN and AR)", async () => {
    daemon.connection = { ...daemon.connection, phase: "connected" };
    vi.spyOn(daemon, "request").mockResolvedValue({
      worktrees: [
        worktreeFixture({
          deps: {
            outcome: "failed",
            blocked_hosts: [
              { host: "npm.corp.internal", port: 8443, reason: "private_address" },
              { host: "169.254.169.254", port: 80, reason: "unallowable_address" },
            ],
            upstream_proxy_detected: false,
          },
        }),
      ],
    });

    render(ThreadBlockedInstallNotice, { props: { threadId: "thr-1", projectId: "proj-1" } });
    await waitFor(() => expect(screen.getByTestId("thread-blocked-install-notice")).toBeTruthy());
    const text = screen.getByTestId("thread-blocked-install-notice").textContent ?? "";
    expect(text).toContain("npm.corp.internal:8443");
    expect(text).toContain("169.254.169.254:80");
    expect(screen.getByTestId("thread-blocked-private-note")).toBeTruthy();
    expect(screen.queryByTestId("thread-blocked-allow-retry")).toBeNull();
    expect(screen.getByTestId("thread-blocked-not-now")).toBeTruthy();

    // Arabic copy renders cleanly too.
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    await waitFor(() =>
      expect(screen.getByTestId("thread-blocked-install-notice").textContent).toContain("توقّف تثبيت الحزم"),
    );
    expect(screen.queryByTestId("thread-blocked-allow-retry")).toBeNull();
  });
});
