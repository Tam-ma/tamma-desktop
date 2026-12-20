/**
 * Per-project remembered approval decisions in Desktop: the approval card's "Always allow" /
 * "Always refuse" (only for a request the daemon can remember) and the remembered decisions
 * listed under Settings → Automation → Environments, each removable.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { parseApprovalMemory } from "../../settings/approval-memory";
import { daemon } from "../../stores/daemon.svelte";
import { normalizeTurnPage, type PendingApproval } from "../../usage/provider-setup";
import ApprovalCard from "../canvas/ApprovalCard.svelte";
import ApprovalMemoryPanel from "../settings/ApprovalMemoryPanel.svelte";
import EnvironmentsPanel from "../settings/EnvironmentsPanel.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  i18n.setLocale("en");
});

const SHAPE = "npm test [option, positional] | tail [option]";
const base: PendingApproval = { turnId: "t1", requestId: "r1", toolName: "Bash", summary: "npm test", detail: "npm test -- --watch=false | tail -n 5", expiresAt: null };

const entries = [
  { entry_id: "am-1", project_id: "p1", shape: SHAPE, decision: "allow", source: "person", decided_by: "you", decided_at: "2026-12-01T10:00:00Z", source_request_id: "r1", action_id: "shell.run" },
  { entry_id: "am-2", project_id: "p2", shape: "rm [option, positional]", decision: "deny", source: "orchestrator", decided_by: "orchestrator", decided_at: "2026-12-02T10:00:00Z", source_request_id: null, action_id: "shell.run" },
];

describe("approval card: always allow / always refuse", () => {
  it("reads the remembered shape from the pending approval, and nothing without one", () => {
    const page = normalizeTurnPage({
      turn_id: "t1",
      pending_approvals: [
        { request: { request_id: "r1", tool_name: "Bash", input: { command: "npm test" } }, remember: { shape: SHAPE } },
        { request: { request_id: "r2", tool_name: "Bash", input: { command: "ls" } }, remember: { shape: "  " } },
        { request: { request_id: "r3", tool_name: "Bash", input: { command: "ls" } } },
      ],
    });
    expect(page.approvals.map((a) => a.remember)).toEqual([{ shape: SHAPE }, undefined, undefined]);
  });

  it("offers no always buttons when the request cannot be remembered", () => {
    render(ApprovalCard, { props: { approval: base, now: 0, projectId: "p1" } });
    expect(screen.queryByTestId("approval-always")).toBeNull();
    expect(screen.queryByRole("button", { name: i18n.t("approval.allowAlways") })).toBeNull();
    expect(screen.queryByRole("button", { name: i18n.t("approval.denyAlways") })).toBeNull();
    expect(screen.getByTestId("approval-approve")).toBeInTheDocument();
    expect(screen.getByTestId("approval-deny")).toBeInTheDocument();
  });

  it.each([
    ["approval.allowAlways", "allow_always"],
    ["approval.denyAlways", "deny_always"],
  ] as const)("shows the shape and %s sends %s", async (label, decision) => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    const onResolved = vi.fn();
    render(ApprovalCard, { props: { approval: { ...base, remember: { shape: SHAPE } }, now: 0, projectId: "p1", onResolved } });
    expect(screen.getByTestId("approval-always-shape")).toHaveTextContent(SHAPE);
    expect(screen.getByTestId("approval-approve")).toHaveTextContent(i18n.t("approval.allowOnce"));
    await userEvent.click(screen.getByRole("button", { name: i18n.t(label) }));
    await waitFor(() => expect(onResolved).toHaveBeenCalledWith(decision));
    const ops = request.mock.calls.filter((c) => c[0] === "daemon_call").map((c) => (c[1] as { op: Record<string, unknown> }).op);
    expect(ops).toEqual([{ op: "provider_approval_respond", turn_id: "t1", request_id: "r1", decision }]);
  });

  it("Allow once and Deny still send the one-time decisions", async () => {
    const request = vi.spyOn(daemon, "request").mockResolvedValue({});
    render(ApprovalCard, { props: { approval: { ...base, remember: { shape: SHAPE } }, now: 0 } });
    await userEvent.click(screen.getByTestId("approval-deny"));
    await waitFor(() => expect(request).toHaveBeenCalled());
    expect((request.mock.calls[0]![1] as { op: Record<string, unknown> }).op["decision"]).toBe("deny");
  });
});

describe("remembered decisions in Settings", () => {
  it("parses the list defensively, reading anything unexpected as a refusal by the person", () => {
    const parsed = parseApprovalMemory({
      entries: [
        ...entries,
        { entry_id: "am-3", project_id: "p1", shape: "make [positional]", decision: "maybe", source: "other" },
        { entry_id: "", project_id: "p1", shape: "ls" },
        { entry_id: "am-5", project_id: "p1", shape: "" },
      ],
    });
    expect(parsed.map((e) => [e.entryId, e.decision, e.source, e.sourceRequestId])).toEqual([
      ["am-1", "allow", "person", "r1"],
      ["am-2", "deny", "orchestrator", null],
      ["am-3", "deny", "person", null],
    ]);
    expect(parseApprovalMemory(null)).toEqual([]);
  });

  it("lists every project's decisions, telling the person's from the Orchestrator's, and Remove drops the row", async () => {
    daemon.state.projects = [
      { id: "p1", name: "Shop" } as (typeof daemon.state.projects)[number],
      { id: "p2", name: "Docs" } as (typeof daemon.state.projects)[number],
    ];
    const call = vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
      if (op.op === "governance_memory_list") return { entries };
      if (op.op === "governance_memory_remove") return { removed: true };
      throw new Error("Unexpected call");
    });
    render(ApprovalMemoryPanel);
    const rows = await screen.findAllByTestId("approval-memory-row");
    expect(rows).toHaveLength(2);
    // Newest first.
    const [orch, person] = rows as [HTMLElement, HTMLElement];
    expect(within(orch).getByTestId("approval-memory-source")).toHaveTextContent(i18n.t("roles.orchestrator"));
    expect(within(orch).getByTestId("approval-memory-decision")).toHaveTextContent(i18n.t("approvalMemory.deny"));
    expect(orch).toHaveTextContent("Docs");
    expect(within(person).getByTestId("approval-memory-source")).toHaveTextContent(i18n.t("approvalMemory.byPerson"));
    expect(within(person).getByTestId("approval-memory-decision")).toHaveTextContent(i18n.t("approvalMemory.allow"));
    expect(person).toHaveTextContent(SHAPE);
    expect(person).toHaveTextContent("Shop");
    expect(person).toHaveTextContent("r1");
    expect(call).toHaveBeenCalledWith({ op: "governance_memory_list" });

    await userEvent.click(screen.getByRole("button", { name: i18n.t("approvalMemory.removeFor", { shape: SHAPE }) }));
    await waitFor(() => expect(screen.getAllByTestId("approval-memory-row")).toHaveLength(1));
    expect(call).toHaveBeenCalledWith({ op: "governance_memory_remove", entry_id: "am-1" });
    expect(screen.queryByText(SHAPE)).toBeNull();
  });

  it("a refused removal keeps the row and says why", async () => {
    vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
      if (op.op === "governance_memory_list") return { entries: [entries[0]] };
      throw new Error("refused");
    });
    render(ApprovalMemoryPanel);
    await userEvent.click(await screen.findByTestId("approval-memory-remove"));
    expect(await screen.findByRole("alert")).toHaveTextContent("refused");
    expect(screen.getAllByTestId("approval-memory-row")).toHaveLength(1);
  });

  it.each(["en", "ar"] as const)("sits with the environment access rules and says they win (%s)", async (locale) => {
    i18n.setLocale(locale);
    vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
      if (op.op === "governance_environments_list") return { targets: [] };
      if (op.op === "governance_memory_list") return { entries: [] };
      throw new Error("Unexpected call");
    });
    render(EnvironmentsPanel);
    const section = await screen.findByTestId("approval-memory");
    expect(screen.getByTestId("settings-environments")).toContainElement(section);
    expect(section).toHaveTextContent(i18n.t("approvalMemory.intro"));
    expect(await within(section).findByText(i18n.t("approvalMemory.none"))).toBeInTheDocument();
  });
});
