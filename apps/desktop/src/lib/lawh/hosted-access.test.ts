// Lawh is only for people signed in with a Tamma account.
//  * Signed out: no Decisions tab, `openDecision` never navigates, and a decision in the chat is
//    answered inline (DecisionCard → `task_respond`, so the workflow gate still resumes).
//  * Signed in: the Decisions tab shows the hosted page (content URL pinned to the content
//    origin), the sync state, "Open in browser" (one-time link → openExternal) and comments.
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import OrcRow from "../components/canvas/OrcRow.svelte";
import RightPane from "../components/right/RightPane.svelte";
import { i18n } from "../i18n/i18n.svelte";
import type { LawhDecision, OrcItem } from "../ipc/types";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import { isRightTabEnabled, resolveRightTab, ui } from "../stores/ui.svelte";
import { lawhAccess } from "./access.svelte";
import { hostedLawh, normalizeHostedView, syncChip } from "./hosted.svelte";

const APP = "https://lawh.example.invalid";
const CONTENT = "https://content.lawh.example.invalid";

function reset(): void {
  Object.assign(daemon.state, initialDaemonState());
  daemon.approvals = [];
  daemon.connection.phase = "connected";
  hostedLawh.status = null;
  hostedLawh.views = {};
  hostedLawh.error = null;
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
    const configured = { configured: true, signedIn: true, linked: true, online: true, pending: 0, blocked: 0, failed: 0 };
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
      if (op === "lawh_hosted_status") return { configured: true, signedIn: true, linked: true, online: true, pending: 0, blocked: 0, failed: 0 };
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

  it("refuses a non-https browser link", async () => {
    const request = vi.spyOn(daemon, "request").mockImplementation((async (cmd: string) => (cmd === "daemon_call" ? { url: "javascript:alert(1)" } : null)) as never);
    await hostedLawh.openInBrowser("storage-plan");
    expect(request.mock.calls.some(([cmd]) => cmd === "open_external")).toBe(false);
    expect(hostedLawh.error).toBeTruthy();
  });
});
