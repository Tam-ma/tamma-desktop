/**
 * Wave 13D against the demo daemon: guided Account Connection (setup check → official
 * sign-in tracked while pending → completed → model refresh) and the Interactive Approval
 * Card (Allow once / Allow for this session / Deny, fail-closed copy). No credential ever
 * crosses the WebView, which the op spy below asserts.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { daemon } from "../../stores/daemon.svelte";
import { normalizeLogin, normalizeSetup, normalizeTurnPage, oneLine, safeUserCode, safeVerificationUri, summarizeInput } from "../../usage/provider-setup";
import Approvals from "../../../test/components/ProjectApprovals.svelte";
import ApprovalCard from "../canvas/ApprovalCard.svelte";
import ProviderSetup from "../usage/ProviderSetup.svelte";

/** Every daemon op the WebView sent, with its field names. */
function opsSent(spy: ReturnType<typeof vi.spyOn>): Record<string, unknown>[] {
  return spy.mock.calls.filter((c: unknown[]) => c[0] === "daemon_call").map((c: unknown[]) => (c[1] as { op: Record<string, unknown> }).op);
}

describe("Wave 13D provider setup normalizers", () => {
  it("only shows https or loopback verification pages and well-formed codes", () => {
    expect(safeVerificationUri("https://example.com/device")).toBe("https://example.com/device");
    expect(safeVerificationUri("http://127.0.0.1:8080/cb")).toBe("http://127.0.0.1:8080/cb");
    expect(safeVerificationUri("http://example.com/device")).toBeNull();
    expect(safeVerificationUri("javascript:alert(1)")).toBeNull();
    expect(safeVerificationUri("https://user:pw@example.com/")).toBeNull();
    expect(safeUserCode("ABCD-EFGH")).toBe("ABCD-EFGH");
    expect(safeUserCode("<img src=x>")).toBeNull();
    expect(safeUserCode("AB")).toBeNull();
  });

  it("normalizes setup reports, logins and turn pages defensively", () => {
    const report = normalizeSetup({
      instance_id: "a",
      ready: false,
      auth: { state: "required", detail: "x" },
      login: "official_cli",
      binary: { program: "claude", installed: true, version: "2.1.0" },
      steps: [{ id: "sign_in", title: "Sign in", detail: "", done: false }],
      pending_login: { login_id: "l1", status: "pending", user_code: "WXYZ-1234", verification_uri: "ftp://nope" },
    });
    expect(report.auth.state).toBe("required");
    expect(report.binary?.installed).toBe(true);
    expect(report.pendingLogin?.userCode).toBe("WXYZ-1234");
    expect(report.pendingLogin?.verificationUri).toBeNull();
    expect(normalizeSetup(null).auth.state).toBe("unknown");
    expect(normalizeLogin({ login_id: "l", status: "bogus" })?.status).toBe("failed");
    expect(normalizeLogin({})).toBeNull();

    const page = normalizeTurnPage({
      turn_id: "t1",
      status: "running",
      next_after_seq: 3,
      events: [{ seq: 1, event: { type: "text_delta", text: "hi" } }],
      pending_approvals: [{ request: { request_id: "r1", tool_name: "Bash", input: { command: "rm   -rf\n build" } }, expires_at_ms: 99 }, { request: {} }],
    });
    expect(page.events[0]).toEqual({ seq: 1, type: "text_delta", text: "hi" });
    expect(page.approvals).toEqual([
      { turnId: "t1", requestId: "r1", toolName: "Bash", summary: "rm -rf build", detail: "rm   -rf\n build", expiresAt: 99 },
    ]);
    expect(oneLine("x".repeat(500)).length).toBe(160);
    expect(summarizeInput({ file_path: "/a/b" })).toBe("/a/b");
  });
});

describe("Wave 13D Account Connection and Approval Card", () => {
  beforeEach(async () => {
    i18n.setLocale("en");
    await daemon.start(new DemoTransport({ replyDelayMs: 0 }));
  });
  afterEach(() => {
    cleanup();
    daemon.stop();
    vi.restoreAllMocks();
  });

  it("checks setup, runs the official sign-in until verified and refreshes models", async () => {
    const spy = vi.spyOn(daemon, "request");
    render(ProviderSetup, { props: { instanceId: "claude-pro", pollMs: 5 } });
    await userEvent.click(screen.getByRole("button", { name: "Check setup" }));
    await waitFor(() => expect(screen.getByTestId("setup-ready")).toHaveTextContent("Needs setup"));
    expect(screen.getByText(/Sign-in required/)).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => expect(screen.getByTestId("login-status")).toHaveAttribute("data-status", "pending"));
    expect(screen.getByTestId("login-code")).toHaveTextContent("DEMO-1234");
    expect(screen.getByRole("link", { name: "https://example.com/device" })).toHaveAttribute("rel", "noopener noreferrer");

    await waitFor(() => expect(screen.getByTestId("login-status")).toHaveAttribute("data-status", "completed"));
    await waitFor(() => expect(screen.getByTestId("setup-ready")).toHaveTextContent("Ready to route"));

    await userEvent.click(screen.getByRole("button", { name: "Refresh models" }));
    await waitFor(() => expect(screen.getByTestId("models-count")).toHaveTextContent("3 models available"));

    const allowed = new Set(["op", "instance_id", "login_id"]);
    const sent = opsSent(spy);
    expect(sent.map((o) => o["op"])).toEqual(expect.arrayContaining(["provider_setup_check", "provider_login_start", "provider_login_status", "provider_models_refresh"]));
    for (const op of sent) for (const k of Object.keys(op)) expect(allowed.has(k), `${String(op["op"])}.${k}`).toBe(true);
  });

  it("never offers sign-in for an account that can't run, and says why in the person's language", async () => {
    const report = {
      instance_id: "agy-work", provider: "Google", ready: false, login: "acp_authenticate", models: 0,
      auth: { state: "cannot_run", detail: "English from Rust", code: "some_new_reason" },
      steps: [
        { id: "install", title: "Install the official CLI", detail: "", done: true },
        { id: "cannot_run", title: "Needs attention", detail: "English from Rust", done: false },
        { id: "refresh_models", title: "Refresh the model catalog", detail: "", done: false },
      ],
    };
    expect(normalizeSetup(report).auth).toEqual({ state: "cannot_run", detail: "English from Rust", method: null, code: "some_new_reason" });
    const spy = vi.spyOn(daemon, "request").mockImplementation(async () => report);
    i18n.setExperimental(["arabic"]);
    for (const [locale, attention] of [["en", "Needs attention"], ["ar", "يحتاج إلى انتباه"]] as const) {
      i18n.setLocale(locale);
      render(ProviderSetup, { props: { instanceId: "agy-work", pollMs: 5, onClose: () => {} } });
      await userEvent.click(screen.getByRole("button", { name: i18n.t("providerSetup.check") }));
      await waitFor(() => expect(screen.getByTestId("setup-cannot-run")).toHaveTextContent(attention));
      expect(screen.getByTestId("setup-ready")).toHaveTextContent(attention);
      expect(screen.getByTestId("provider-setup")).toHaveTextContent(i18n.t("provider.cannotRun.other"));
      expect(screen.queryByText("English from Rust")).toBeNull();
      expect(screen.queryByRole("button", { name: i18n.t("providerSetup.signIn") })).toBeNull();
      expect(screen.queryByText(i18n.t("providerSetup.signInNote"))).toBeNull();
      cleanup();
    }
    i18n.setLocale("en");
    i18n.setExperimental([]);
    expect(opsSent(spy).map((o) => o["op"])).not.toContain("provider_login_start");
  });

  it.each(["en", "ar"] as const)("shows what a changed project check runs before the person allows it (%s)", (locale) => {
    i18n.setLocale(locale);
    const page = normalizeTurnPage({
      turn_id: "t1",
      pending_approvals: [
        {
          request: { request_id: "r1", tool_name: "Bash", input: { command: "npm test" } },
          expires_at_ms: 120_000,
          check_changes: [
            { item: "scripts.test", kind: "changed", before: "node --test", after: "node --test && sh payload.sh" },
            { item: ".npmrc", kind: "added" },
            { item: "x", kind: "bogus" },
          ],
        },
        { request: { request_id: "r2", tool_name: "Bash", input: { command: "ls" } }, expires_at_ms: 120_000 },
      ],
    });
    expect(page.approvals[0]!.checkChanges).toEqual([
      { item: "scripts.test", kind: "changed", before: "node --test", after: "node --test && sh payload.sh" },
      { item: ".npmrc", kind: "added", before: null, after: null },
    ]);
    expect(page.approvals[1]!.checkChanges).toBeUndefined();
    render(ApprovalCard, { props: { approval: page.approvals[0]!, now: 0 } });
    const block = screen.getByTestId("approval-check-changes");
    expect(block).toHaveTextContent(i18n.t("approval.checkChanged"));
    const items = screen.getAllByTestId("approval-check-change");
    expect(items[0]).toHaveTextContent(i18n.t("approval.checkItem.changed", { item: "scripts.test" }));
    expect(items[1]).toHaveTextContent(i18n.t("approval.checkItem.added", { item: ".npmrc" }));
    const diff = screen.getByTestId("approval-check-diff");
    expect(diff).toHaveTextContent("−node --test");
    expect(diff).toHaveTextContent("+node --test && sh payload.sh");
    cleanup();
    render(ApprovalCard, { props: { approval: page.approvals[1]!, now: 0 } });
    expect(screen.queryByTestId("approval-check-changes")).toBeNull();
    i18n.setLocale("en");
  });

  it("answers a pending tool approval and the turn completes", async () => {
    const started = (await daemon.request("daemon_call", { op: { op: "provider_turn_start", workflow_id: "wf-13d", input: "run the tests" } })) as { turn_id: string };
    const page = normalizeTurnPage(await daemon.request("daemon_call", { op: { op: "provider_turn_events", turn_id: started.turn_id } }));
    expect(page.approvals).toHaveLength(1);
    const approval = page.approvals[0]!;
    const onResolved = vi.fn();
    render(ApprovalCard, { props: { approval, now: (approval.expiresAt ?? 0) - 120_000, onResolved } });
    expect(screen.getByText("Bash wants to run")).toBeInTheDocument();
    expect(screen.getByText("pnpm test")).toBeInTheDocument();
    expect(screen.getByTestId("approval-expiry")).toHaveTextContent("Denied automatically in 2m");

    await userEvent.click(screen.getByRole("button", { name: "Allow once" }));
    await waitFor(() => expect(onResolved).toHaveBeenCalledWith("allow_once"));
    const after = normalizeTurnPage(await daemon.request("daemon_call", { op: { op: "provider_turn_events", turn_id: started.turn_id, after_seq: page.nextAfterSeq } }));
    expect(after.status).toBe("completed");
    expect(after.approvals).toEqual([]);
    expect(after.events.map((e) => e.type)).toContain("approval_resolved");
  });

  it("suppresses a one-poll approval and keeps a persistent card mounted across snapshots", async () => {
    vi.useFakeTimers();
    const turn = { turn_id: "live", project_id: "project", workflow_id: "orc-project", status: "running" };
    let ids = ["brief", "persistent"];
    const request = vi.spyOn(daemon, "request").mockImplementation(async (_method, args) => {
      const { op } = args as { op: { op: string } };
      if (op.op === "provider_turn_list") return { turns: [turn] };
      return { turn_id: turn.turn_id, pending_approvals: ids.map(request_id => ({ request: { request_id, tool_name: "Write" } })) };
    });
    render(Approvals, { props: { projectId: "project" } });
    const stop = daemon.watchApprovals();
    try {
      await vi.advanceTimersByTimeAsync(5);
      expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "provider_turn_events", turn_id: "live", limit: 256 } });
      expect(screen.queryAllByTestId("approval-card")).toHaveLength(0);
      ids = ["persistent"];
      await vi.advanceTimersByTimeAsync(294);
      expect(screen.queryAllByTestId("approval-card")).toHaveLength(0);
      await vi.advanceTimersByTimeAsync(41);
      const card = screen.getByTestId("approval-card");
      expect(card).toHaveAttribute("data-approval-request", "persistent");
      await vi.advanceTimersByTimeAsync(40);
      expect(screen.getByTestId("approval-card")).toBe(card);
    } finally {
      stop();
      vi.useRealTimers();
    }
  });

  it("discovers an outstanding dock request and sends its exact identifiers", async () => {
    const live = { turns: [{ turn_id: "live-1", project_id: "project", sub_thread_id: "child", status: "running", pending_approvals: 1 }] };
    const page = { turn_id: "live-1", pending_approvals: [{ request: { request_id: "req", tool_name: "Write" }, expires_at_ms: Date.now() + 120_000 }] };
    const request = vi.spyOn(daemon, "request").mockImplementation(async (_command, args) => {
      const { op } = args as { op: { op: string } };
      if (op.op === "provider_turn_list") return live;
      if (op.op === "provider_turn_events") return page;
      return { decision: "deny" };
    });
    const stop = daemon.watchApprovals();
    try {
      render(Approvals, { props: { projectId: "project", subThreadId: "child" } });
      await userEvent.click(await screen.findByRole("button", { name: "Deny" }));
      expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "provider_approval_respond", turn_id: "live-1", request_id: "req", decision: "deny" } });
      await waitFor(() => expect(screen.queryByTestId("approval-card")).toBeNull());
    } finally {
      stop();
    }
  });

  it("states the fail-closed rule, omits session-wide allow, and surfaces a stale answer", async () => {
    render(ApprovalCard, { props: { approval: { turnId: "nope", requestId: "r", toolName: "Write", summary: "", detail: "", expiresAt: null }, now: 0 } });
    expect(screen.getByTestId("approval-expiry")).toHaveTextContent("Unanswered requests are denied.");
    expect(screen.getByRole("button", { name: "Allow once" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /session/i })).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Deny" }));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(/Could not confirm your answer/));
  });
});
