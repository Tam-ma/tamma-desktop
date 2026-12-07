// Lawh is only for people signed in with a Tamma account who turned "Decisions on the web" on.
//  * Signed out: no Decisions tab, `openDecision` never navigates, and a decision in the chat is
//    answered inline (DecisionCard → `task_respond`, so the workflow gate still resumes).
//  * Signed in but off (the default): exactly like signed out, nothing is sent; Settings shows
//    what would be sent and the switch, plus export and delete.
//  * Signed in and on: the Decisions tab shows the hosted page (content URL pinned to the content
//    origin), the sync state, "Open in browser" (one-time link → openExternal) and comments.
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import OrcRow from "../components/canvas/OrcRow.svelte";
import RightPane from "../components/right/RightPane.svelte";
import WebDecisionsPanel from "../components/prefs/WebDecisionsPanel.svelte";
import { i18n } from "../i18n/i18n.svelte";
import type { LawhDecision, OrcItem } from "../ipc/types";
import { tammaAi } from "../brain/brain.svelte";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import { isRightTabEnabled, resolveRightTab, ui } from "../stores/ui.svelte";
import { lawhAccess } from "./access.svelte";
import { hostedLawh, NO_HOSTED_DATA, normalizeHostedView, syncChip } from "./hosted.svelte";
import { TransportError } from "../ipc/transport";

const APP = "https://lawh.example.invalid";
const CONTENT = "https://content.lawh.example.invalid";

function reset(): void {
  Object.assign(daemon.state, initialDaemonState());
  daemon.approvals = [];
  daemon.connection.phase = "connected";
  hostedLawh.status = null;
  hostedLawh.views = {};
  hostedLawh.error = null;
  hostedLawh.exportedTo = null;
  hostedLawh.erased = null;
  hostedLawh.rightsError = null;
  hostedLawh.busy = false;
  hostedLawh.nothingHosted = false;
  ui.focusDecision = null;
  i18n.setLocale("en");
}

beforeEach(reset);
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  reset();
});

const taskGate: LawhDecision = {
  id: "task-gate-1",
  projectId: "p1",
  workflowId: "wf-1",
  title: "Ship the sort fix?",
  summary: "The tests pass.",
  url: "",
  status: "pending",
  at: 1000,
  severity: "normal",
  source: "task",
  taskKind: "acceptance",
  taskRevision: 3,
  options: [
    { id: "accept", label: "Accept", votes: 0, recommended: true },
    { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
  ],
  myVote: null,
  lockedOption: null,
};

const lawhPage: LawhDecision = {
  id: "lawh-d-1",
  projectId: "p1",
  title: "Pick a storage plan",
  summary: "Two options.",
  url: "",
  status: "pending",
  at: 2000,
  severity: "normal",
  source: "lawh",
  pageId: "storage-plan",
  workspace: "personal",
  revision: 1,
  answerSeq: 0,
  options: [{ id: "a", label: "Plan A", votes: 0, recommended: true }],
  myVote: null,
  lockedOption: null,
};

describe("signed out: no Lawh, decisions are answered in the chat", () => {
  beforeEach(() => {
    lawhAccess.signedIn = false;
  });

  it("hides the Decisions tab and never navigates to it", () => {
    expect(isRightTabEnabled("lawh", [])).toBe(false);
    expect(resolveRightTab("lawh", [])).not.toBe("lawh");
    ui.openDecision("task-gate-1");
    expect(ui.focusDecision).toBeNull();
    expect(ui.rightTab).not.toBe("lawh");

    render(RightPane);
    expect(screen.queryByRole("tab", { name: "Decisions" })).toBeNull();
    expect(screen.queryByTestId("lawh-hosted-bar")).toBeNull();
  });

  it("answers a decision inline through task.respond", async () => {
    daemon.state.decisions = [taskGate];
    const request = vi.spyOn(daemon, "request").mockResolvedValue({ task: { task_id: "task-gate-1" } } as never);
    const item: OrcItem = { kind: "decision", id: "o-1", decisionId: "task-gate-1", title: taskGate.title, severity: "normal", at: 1000 };
    render(OrcRow, { props: { item } });

    expect(screen.getByTestId("orc-row-inline-decision")).toBeInTheDocument();
    await userEvent.click(screen.getByTestId("decision-option-accept"));
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith(
        "daemon_call",
        expect.objectContaining({ op: expect.objectContaining({ op: "task_respond", task_id: "task-gate-1", expected_revision: 3, response: "accept" }) }),
      ),
    );
    // Nothing reaches Lawh while signed out.
    expect(request.mock.calls.some(([, a]) => String((a as { op?: { op?: string } })?.op?.op ?? "").startsWith("lawh_"))).toBe(false);
  });

  it("shows a loading row with no button while the decision is not loaded yet", () => {
    daemon.state.decisions = [];
    const item: OrcItem = { kind: "decision", id: "o-1", decisionId: "task-gate-1", title: taskGate.title, severity: "normal", at: 1000 };
    render(OrcRow, { props: { item } });
    expect(screen.getByTestId("orc-row-inline-loading")).toHaveTextContent("Loading details");
    expect(screen.queryByTestId("orc-row-review")).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
  });
});

describe("signed in: hosted Lawh in the Decisions tab", () => {
  beforeEach(() => {
    lawhAccess.signedIn = true;
  });

  it("keeps the old row in the chat and opens the Decisions pane", () => {
    daemon.state.decisions = [taskGate];
    const item: OrcItem = { kind: "decision", id: "o-1", decisionId: "task-gate-1", title: taskGate.title, severity: "normal", at: 1000 };
    render(OrcRow, { props: { item } });
    expect(screen.queryByTestId("orc-row-inline-decision")).toBeNull();
    ui.openDecision("task-gate-1");
    expect(ui.focusDecision).toBe("task-gate-1");
    expect(ui.rightTab).toBe("lawh");
  });

  it("pins the frame URL to the reported content origin", () => {
    const ok = normalizeHostedView({ state: "hosted", contentUrl: `${CONTENT}/s/x/index.html`, contentOrigin: CONTENT, online: true });
    expect(ok.contentUrl).toBe(`${CONTENT}/s/x/index.html`);
    expect(ok.contentOrigin).toBe(CONTENT);
    const off = normalizeHostedView({ state: "hosted", contentUrl: `${APP}/s/x/index.html`, contentOrigin: CONTENT });
    expect(off.contentUrl).toBeNull();
    expect(off.contentOrigin).toBeNull();
    const plain = normalizeHostedView({ state: "hosted", contentUrl: "http://content.lawh.example.invalid/x", contentOrigin: "http://content.lawh.example.invalid" });
    expect(plain.contentUrl).toBeNull();
    expect(normalizeHostedView({ state: "nonsense" }).state).toBe("local");
  });

  it("names the sync state: hosted, queued offline, sending, blocked by the scanner, or this computer only", () => {
    const configured = { configured: true, signedIn: true, optedIn: true, linked: true, online: true, pending: 0, blocked: 0, failed: 0 };
    const view = (state: string, extra: Record<string, unknown> = {}) => normalizeHostedView({ state, ...extra });
    expect(syncChip(null, null).key).toBe("lawh.sync.localOnly");
    expect(syncChip(null, configured).key).toBe("lawh.sync.checking");
    expect(syncChip(view("hosted"), configured)).toMatchObject({ key: "lawh.sync.hosted", tone: "ok" });
    expect(syncChip(view("queued", { pending: 2, online: false }), configured)).toMatchObject({ key: "lawh.sync.queued", tone: "warn", count: 2 });
    expect(syncChip(view("queued", { pending: 1, online: true }), configured)).toMatchObject({ key: "lawh.sync.sending", count: 1 });
    expect(syncChip(view("blocked", { blocked: 1 }), configured)).toMatchObject({ key: "lawh.sync.blocked", tone: "danger" });
  });

  it("shows the hosted page, opens it in the browser and posts comments", async () => {
    daemon.state.projects = [
      { id: "p1", name: "storage", scratch: false, branch: "main", pr: null, status: "running", currentTask: "", activeSubThreads: 0, pendingDecisions: 1, completed: false },
    ];
    daemon.state.activeProjectId = "p1";
    daemon.state.decisions = [lawhPage];
    vi.spyOn(daemon, "refreshDecisions").mockResolvedValue([]);
    vi.spyOn(daemon, "refreshTasks").mockResolvedValue([]);
    const calls: Array<{ cmd: string; args: unknown }> = [];
    vi.spyOn(daemon, "request").mockImplementation((async (cmd: string, args: unknown) => {
      calls.push({ cmd, args });
      if (cmd === "open_external") return null;
      const op = (args as { op: { op: string } }).op.op;
      if (op === "lawh_hosted_status") return { configured: true, signedIn: true, optedIn: true, linked: true, online: true, pending: 0, blocked: 0, failed: 0 };
      if (op === "lawh_hosted_view")
        return { state: "hosted", contentUrl: `${CONTENT}/s/storage-plan/index.html`, contentOrigin: CONTENT, webUrl: `${APP}/t/w/p/storage-plan`, online: true, pending: 0, blocked: 0 };
      if (op === "lawh_hosted_open") return { url: `${APP}/auth/handoff?code=one-time` };
      if (op === "lawh_comment_post") return { comment: { id: "c1" } };
      return null;
    }) as never);
    ui.setRightTab("lawh");
    render(RightPane);

    await waitFor(() => expect(screen.getByTestId("lawh-sync-state")).toHaveAttribute("data-state", "hosted"));
    expect(screen.getByTestId("lawh-sync-state")).toHaveTextContent("On the web");
    const frame = document.querySelector("iframe");
    expect(frame?.getAttribute("src")).toBe(`${CONTENT}/s/storage-plan/index.html`);
    expect(frame?.getAttribute("sandbox") ?? "").not.toContain("allow-same-origin");

    await userEvent.click(screen.getByTestId("lawh-open-browser"));
    await waitFor(() => expect(calls.some((c) => c.cmd === "open_external")).toBe(true));
    const opIdx = calls.findIndex((c) => c.cmd === "daemon_call" && (c.args as { op: { op: string } }).op.op === "lawh_hosted_open");
    const extIdx = calls.findIndex((c) => c.cmd === "open_external");
    expect(opIdx).toBeGreaterThanOrEqual(0);
    expect(extIdx).toBeGreaterThan(opIdx);
    expect(calls[extIdx]!.args).toEqual({ url: `${APP}/auth/handoff?code=one-time` });

    await userEvent.type(screen.getByLabelText("Comment on this page"), "Plan A, please");
    await userEvent.click(screen.getByTestId("lawh-comment-send"));
    await waitFor(() => expect(screen.getByText("Comment saved.")).toBeInTheDocument());
    const post = calls.find((c) => c.cmd === "daemon_call" && (c.args as { op: { op: string } }).op.op === "lawh_comment_post");
    expect((post!.args as { op: unknown }).op).toEqual({ op: "lawh_comment_post", page: "storage-plan", body: "Plan A, please", workspace: "personal" });
  });

  it("has one external-open button on the hosted Decisions tab", async () => {
    daemon.state.projects = [
      { id: "p1", name: "storage", scratch: false, branch: "main", pr: null, status: "running", currentTask: "", activeSubThreads: 0, pendingDecisions: 1, completed: false },
    ];
    daemon.state.activeProjectId = "p1";
    daemon.state.decisions = [lawhPage];
    vi.spyOn(daemon, "refreshDecisions").mockResolvedValue([]);
    vi.spyOn(daemon, "refreshTasks").mockResolvedValue([]);
    vi.spyOn(daemon, "request").mockImplementation((async (_cmd: string, args: unknown) => {
      const op = (args as { op: { op: string } }).op.op;
      if (op === "lawh_hosted_status") return { configured: true, signedIn: true, optedIn: true, linked: true, online: true, pending: 0, blocked: 0, failed: 0 };
      if (op === "lawh_hosted_view") return { state: "hosted", contentUrl: `${CONTENT}/s/storage-plan/index.html`, contentOrigin: CONTENT, online: true };
      return null;
    }) as never);
    ui.setRightTab("lawh");
    render(RightPane);
    await waitFor(() => expect(screen.getByTestId("lawh-open-browser")).toBeInTheDocument());
    expect(screen.queryByTestId("right-open-externally")).toBeNull();
    expect(screen.queryAllByRole("button", { name: /open (externally|in browser)/i })).toHaveLength(1);
    // The comment form comes after the decision cards.
    const form = screen.getByTestId("lawh-comment-form");
    const card = screen.getByTestId("decision-lawh-d-1");
    expect(card.compareDocumentPosition(form) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("Sync now reloads the page views on screen", async () => {
    let state = "queued";
    const request = vi.spyOn(daemon, "request").mockImplementation((async (_cmd: string, args: unknown) => {
      const op = (args as { op: { op: string } }).op.op;
      if (op === "lawh_hosted_sync") {
        state = "hosted";
        return { configured: true, signedIn: true, optedIn: true, linked: true, online: true, pending: 0, blocked: 0, failed: 0 };
      }
      if (op === "lawh_hosted_view") return { state, pending: state === "queued" ? 1 : 0, online: true, contentUrl: `${CONTENT}/s/x/index.html`, contentOrigin: CONTENT };
      return null;
    }) as never);
    await hostedLawh.view("storage-plan", "personal");
    expect(hostedLawh.views["storage-plan"]?.state).toBe("queued");
    await hostedLawh.syncNow();
    expect(hostedLawh.views["storage-plan"]?.state).toBe("hosted");
    expect(request).toHaveBeenLastCalledWith("daemon_call", { op: { op: "lawh_hosted_view", page: "storage-plan", workspace: "personal" } });
  });

  it("forgets hosted views and status on sign-out and on an account switch", async () => {
    let signedIn = true;
    let email = "a@example.invalid";
    vi.spyOn(daemon, "request").mockImplementation((async (_cmd: string, args: unknown) => {
      const op = (args as { op: { op: string } }).op.op;
      if (op === "brain_status") return { signed_in: signedIn, email, configured: true };
      if (op === "lawh_hosted_view") return { state: "hosted", contentUrl: `${CONTENT}/s/x/index.html`, contentOrigin: CONTENT, online: true };
      if (op === "lawh_hosted_status") return { configured: true, signedIn: true, optedIn: true, linked: true };
      return null;
    }) as never);
    await tammaAi.refresh();
    expect(lawhAccess.signedIn).toBe(true);
    // The account's own choice is read back after sign-in.
    await waitFor(() => expect(lawhAccess.enabled).toBe(true));
    await hostedLawh.view("storage-plan");
    await hostedLawh.refreshStatus();
    expect(hostedLawh.views["storage-plan"]).toBeDefined();

    // Same account again: kept.
    await tammaAi.refresh();
    expect(hostedLawh.views["storage-plan"]).toBeDefined();
    // Another account: forgotten (its own choice is read again).
    email = "b@example.invalid";
    await tammaAi.refresh();
    expect(hostedLawh.views).toEqual({});
    await waitFor(() => expect(lawhAccess.enabled).toBe(true));
    // Signed out: forgotten and Lawh is off.
    await hostedLawh.view("storage-plan");
    signedIn = false;
    await tammaAi.refresh();
    expect(lawhAccess.signedIn).toBe(false);
    expect(hostedLawh.views).toEqual({});
    // A full store reset signs Lawh out too; a reconnect reset keeps the place (re-read on reconnect).
    lawhAccess.signedIn = true;
    tammaAi.reset({ keepLinkFailure: true });
    expect(lawhAccess.signedIn).toBe(true);
    tammaAi.reset();
    expect(lawhAccess.signedIn).toBe(false);
  });

  it("refuses a non-https browser link", async () => {
    const request = vi.spyOn(daemon, "request").mockImplementation((async (cmd: string) => (cmd === "daemon_call" ? { url: "javascript:alert(1)" } : null)) as never);
    await hostedLawh.openInBrowser("storage-plan");
    expect(request.mock.calls.some(([cmd]) => cmd === "open_external")).toBe(false);
    expect(hostedLawh.error).toBeTruthy();
  });
});

describe("signed in, web decisions off (the default): nothing is sent", () => {
  beforeEach(() => {
    lawhAccess.signedIn = true;
    lawhAccess.enabled = false;
  });

  it("works exactly like signed out: no Decisions tab, decisions answered in the chat, no Lawh call", async () => {
    expect(isRightTabEnabled("lawh", [])).toBe(false);
    ui.openDecision("task-gate-1");
    expect(ui.focusDecision).toBeNull();
    daemon.state.decisions = [taskGate];
    const request = vi.spyOn(daemon, "request").mockResolvedValue({ task: { task_id: "task-gate-1" } } as never);
    const item: OrcItem = { kind: "decision", id: "o-1", decisionId: "task-gate-1", title: taskGate.title, severity: "normal", at: 1000 };
    render(OrcRow, { props: { item } });
    expect(screen.getByTestId("orc-row-inline-decision")).toBeInTheDocument();
    expect(await hostedLawh.view("storage-plan")).toBeNull();
    await hostedLawh.syncNow();
    expect(await daemon.refreshDecisions()).toEqual([]);
    expect(request.mock.calls.some(([, a]) => String((a as { op?: { op?: string } })?.op?.op ?? "").startsWith("lawh_"))).toBe(false);
  });

  it("Settings says what is sent before the switch, and the switch turns it on", async () => {
    const request = vi.spyOn(daemon, "request").mockImplementation((async (_cmd: string, args: unknown) => {
      const op = (args as { op: { op: string; enabled?: boolean } }).op;
      if (op.op === "lawh_hosted_status") return { configured: true, signedIn: true, optedIn: false };
      if (op.op === "lawh_hosted_consent") return { configured: true, signedIn: true, optedIn: op.enabled === true };
      return null;
    }) as never);
    render(WebDecisionsPanel);
    const notice = screen.getByTestId("web-decisions-notice");
    for (const word of ["pages", "decisions", "answers", "comments", "evidence", "home folder", "environment", "conversation context", "logs", "EU", "12 months"]) {
      expect(notice.textContent ?? "").toContain(word);
    }
    const toggle = screen.getByTestId("web-decisions-toggle");
    expect(toggle).toHaveAttribute("aria-checked", "false");
    await userEvent.click(toggle);
    await waitFor(() => expect(lawhAccess.on).toBe(true));
    expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "lawh_hosted_consent", enabled: true } });
    expect(isRightTabEnabled("lawh", [])).toBe(true);
    await userEvent.click(screen.getByTestId("web-decisions-toggle"));
    await waitFor(() => expect(lawhAccess.on).toBe(false));
    expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "lawh_hosted_consent", enabled: false } });
  });

  it("exports everything and deletes the web data only after a confirmation", async () => {
    lawhAccess.enabled = true;
    const request = vi.spyOn(daemon, "request").mockImplementation((async (_cmd: string, args: unknown) => {
      const op = (args as { op: { op: string } }).op;
      if (op.op === "lawh_hosted_status") return { configured: true, signedIn: true, optedIn: true };
      if (op.op === "lawh_hosted_export") return { path: "/tmp/example/tamma-lawh-export-1.json", pages: 2, bytes: 10 };
      if (op.op === "lawh_hosted_delete_workspace") return { erased: true, optedIn: false };
      return null;
    }) as never);
    render(WebDecisionsPanel);
    await userEvent.click(screen.getByTestId("web-decisions-export"));
    expect(await screen.findByTestId("web-decisions-exported")).toHaveTextContent("tamma-lawh-export-1.json");

    await userEvent.click(screen.getByTestId("web-decisions-delete-workspace"));
    expect(screen.getByTestId("web-decisions-confirm")).toHaveAttribute("data-scope", "workspace");
    expect(request.mock.calls.some(([, a]) => (a as { op: { op: string } }).op.op === "lawh_hosted_delete_workspace")).toBe(false);
    await userEvent.click(screen.getByTestId("web-decisions-confirm-cancel"));
    expect(screen.queryByTestId("web-decisions-confirm")).toBeNull();

    await userEvent.click(screen.getByTestId("web-decisions-delete-workspace"));
    await userEvent.click(screen.getByTestId("web-decisions-confirm-delete"));
    await waitFor(() => expect(screen.getByTestId("web-decisions-erased")).toBeInTheDocument());
    expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "lawh_hosted_delete_workspace", confirmed: true } });
    expect(lawhAccess.on).toBe(false);
    expect(isRightTabEnabled("lawh", [])).toBe(false);
  });

  it("without a web address in this build, nothing can be turned on, exported or deleted", async () => {
    vi.spyOn(daemon, "request").mockImplementation((async (_cmd: string, args: unknown) => {
      const op = (args as { op: { op: string } }).op;
      if (op.op === "lawh_hosted_status") return { configured: false, signedIn: true, optedIn: false };
      return null;
    }) as never);
    render(WebDecisionsPanel);
    expect(await screen.findByTestId("web-decisions-unavailable")).toBeInTheDocument();
    expect(screen.getByTestId("web-decisions-toggle")).toBeDisabled();
    for (const id of ["web-decisions-export", "web-decisions-delete-account", "web-decisions-delete-workspace"]) expect(screen.getByTestId(id)).toBeDisabled();
  });

  it("says plainly when there is nothing on the web to export", async () => {
    vi.spyOn(daemon, "request").mockImplementation((async (_cmd: string, args: unknown) => {
      const op = (args as { op: { op: string } }).op;
      if (op.op === "lawh_hosted_status") return { configured: true, signedIn: true, optedIn: false };
      if (op.op === "lawh_hosted_export") throw new TransportError(NO_HOSTED_DATA, "hosted Lawh is unavailable");
      return null;
    }) as never);
    render(WebDecisionsPanel);
    await userEvent.click(screen.getByTestId("web-decisions-export"));
    expect(await screen.findByTestId("web-decisions-nothing")).toHaveTextContent("nothing to export");
    expect(screen.queryByTestId("web-decisions-error")).toBeNull();
  });

  it("signed out, the switch is disabled and the data controls are hidden", () => {
    lawhAccess.signedIn = false;
    render(WebDecisionsPanel);
    expect(screen.getByTestId("web-decisions-toggle")).toBeDisabled();
    expect(screen.queryByTestId("web-decisions-rights")).toBeNull();
  });
});
