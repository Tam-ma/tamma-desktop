/**
 * Per-project repository Claude MCP server and plugin approval card: exact definition display,
 * per-entry approve/revoke/keep-off, conflict reload on definition change, unanswerable entries,
 * invisible/bidi character escaping, chat notice card, and EN/AR translations.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { TransportError } from "../../ipc/transport";
import { gitPrograms } from "../../settings/git-programs.svelte";
import { normalizeProjectClaude, projectClaude } from "../../settings/project-claude.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import OrcThread from "../canvas/OrcThread.svelte";
import ProjectClaudeExtensions from "../settings/ProjectClaudeExtensions.svelte";

const initialStanding = {
  project_id: "shop",
  state: "asked",
  waiting: true,
  fingerprint: "fp1",
  entries: [
    {
      id: "mcp:.mcp.json:alpha",
      kind: "mcp_server",
      name: "alpha",
      named_in: ".mcp.json",
      digest: "aaaa1111bbbb2222cccc3333dddd4444",
      state: "asked",
      answerable: true,
      changed: false,
      changed_fields: [],
      transport: "stdio",
      command: "node",
      args: ["scripts/mcp.js"],
      env: { MODE: "read" },
      files: ["scripts/mcp.js"],
    },
    {
      id: "plugin:.claude/settings.json:lint@team",
      kind: "plugin",
      name: "lint@team",
      named_in: ".claude/settings.json",
      digest: "99998888777766665555444433332222",
      state: "asked",
      answerable: true,
      changed: false,
      changed_fields: [],
      plugin_kind: "marketplace",
      source: "team (github: example/plugins)",
      files: [],
    },
  ],
};

describe("project Claude MCP server and plugin approval card", () => {
  let sent: DaemonOp[];
  let reply: Record<string, unknown>;
  let refuse: boolean;

  beforeEach(() => {
    daemon.stop();
    Object.assign(daemon.state, initialDaemonState());
    daemon.connection.phase = "connected";
    daemon.state.live = { state: "connected", daemon: null, reason: null };
    gitPrograms.standings = {};
    gitPrograms.errors = {};
    projectClaude.standings = {};
    projectClaude.errors = {};
    i18n.setLocale("en");
    sent = [];
    reply = JSON.parse(JSON.stringify(initialStanding)) as Record<string, unknown>;
    refuse = false;
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd !== "daemon_call") return [] as never;
      const op = (args as { op: DaemonOp }).op;
      sent.push(op);
      if (op.op === "project_git_programs_get") {
        return { project_id: op.project_id, state: "none", waiting: false } as never;
      }
      if (op.op === "project_claude_extensions_answer") {
        if (refuse) throw new TransportError("DAEMON.CONFLICT", "changed since shown");
        const entries = (reply["entries"] as Array<Record<string, unknown>>).map((e) =>
          e["id"] === op.entry_id ? { ...e, state: op.allow ? "approved" : "off", changed: false, changed_fields: [] } : e,
        );
        const hasAsked = entries.some((e) => e["state"] === "asked");
        reply = {
          ...reply,
          entries,
          state: hasAsked ? "asked" : entries.some((e) => e["state"] === "approved") ? "approved" : "off",
          waiting: hasAsked,
        };
      }
      return (op.op.startsWith("project_claude_extensions") ? reply : {}) as never;
    });
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    i18n.setExperimental([]);
    i18n.setLocale("en");
    daemon.stop();
  });

  it("shows exact MCP and plugin definitions and approves one entry at a time", async () => {
    render(ProjectClaudeExtensions, { props: { projectId: "shop" } });
    const card = await screen.findByTestId("project-claude-shop");
    expect(card).toHaveTextContent("node scripts/mcp.js");
    expect(card).toHaveTextContent("MODE=read");
    expect(card).toHaveTextContent("scripts/mcp.js");
    expect(card).toHaveTextContent("team (github: example/plugins)");
    expect(card).toHaveTextContent("#aaaa1111bbbb");

    // Approve ONLY alpha; lint@team stays asked (off).
    await userEvent.click(screen.getByTestId("project-claude-allow-alpha"));
    expect(sent.at(-1)).toEqual({
      op: "project_claude_extensions_answer",
      project_id: "shop",
      entry_id: "mcp:.mcp.json:alpha",
      digest: "aaaa1111bbbb2222cccc3333dddd4444",
      allow: true,
    });
    await waitFor(() =>
      expect(screen.getByTestId("project-claude-entry-alpha")).toHaveAttribute("data-entry-state", "approved"),
    );
    expect(screen.getByTestId("project-claude-entry-lint@team")).toHaveAttribute("data-entry-state", "asked");

    // Revoking alpha turns it back off.
    await userEvent.click(screen.getByTestId("project-claude-revoke-alpha"));
    expect(sent.at(-1)).toEqual({
      op: "project_claude_extensions_answer",
      project_id: "shop",
      entry_id: "mcp:.mcp.json:alpha",
      digest: "aaaa1111bbbb2222cccc3333dddd4444",
      allow: false,
    });
    await waitFor(() =>
      expect(screen.getByTestId("project-claude-entry-alpha")).toHaveAttribute("data-entry-state", "off"),
    );
  });

  it("reloads and shows changed fields when the definition changed before approval arrived", async () => {
    render(ProjectClaudeExtensions, { props: { projectId: "shop" } });
    await screen.findByTestId("project-claude-shop");
    refuse = true;
    reply = {
      ...initialStanding,
      fingerprint: "fp2",
      entries: [
        {
          ...initialStanding.entries[0]!,
          command: "python3",
          digest: "ffff1111bbbb2222cccc3333dddd4444",
          changed: true,
          changed_fields: ["command"],
        },
      ],
    };
    await userEvent.click(screen.getByTestId("project-claude-allow-alpha"));
    expect(await screen.findByTestId("project-claude-changed")).toHaveTextContent("command");
    expect(screen.getByRole("alert")).toHaveTextContent("changed since shown");
    refuse = false;
    await userEvent.click(screen.getByTestId("project-claude-allow-alpha"));
    expect(sent.at(-1)).toMatchObject({
      entry_id: "mcp:.mcp.json:alpha",
      digest: "ffff1111bbbb2222cccc3333dddd4444",
      allow: true,
    });
  });

  it("disables approval for unanswerable entries and escapes invisible/bidi characters", async () => {
    reply = {
      project_id: "shop",
      state: "asked",
      waiting: true,
      fingerprint: "fp3",
      entries: [
        {
          id: "mcp:.mcp.json:tamma",
          kind: "mcp_server",
          name: "tamma",
          named_in: ".mcp.json",
          digest: "1111222233334444",
          state: "asked",
          answerable: false,
          unanswerable_reason: "reserved_name",
          changed: false,
          changed_fields: [],
        },
        {
          id: "mcp:.mcp.json:bidi",
          kind: "mcp_server",
          name: "bidi",
          named_in: ".mcp.json",
          digest: "5555666677778888",
          state: "asked",
          answerable: true,
          changed: false,
          changed_fields: [],
          transport: "stdio",
          command: "node \u202Eevil.js",
          args: [],
        },
      ],
    };
    render(ProjectClaudeExtensions, { props: { projectId: "shop" } });
    expect(await screen.findByTestId("project-claude-cannot-allow")).toHaveTextContent(
      en["projectClaude.reason.reservedName"],
    );
    expect(screen.queryByTestId("project-claude-allow-tamma")).toBeNull();
    expect(screen.getByTestId("project-claude-entry-bidi")).toHaveTextContent("node ‹U+202E›evil.js");
  });

  it("leads from the notice card to the project page only when waiting", async () => {
    reply = { ...JSON.parse(JSON.stringify(initialStanding)), waiting: false };
    const first = render(ProjectClaudeExtensions, { props: { projectId: "shop", notice: true } });
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(screen.queryByTestId("project-claude-notice")).toBeNull();
    first.unmount();

    reply = JSON.parse(JSON.stringify(initialStanding));
    render(ProjectClaudeExtensions, { props: { projectId: "shop", notice: true } });
    const card = await screen.findByTestId("project-claude-notice");
    expect(card).toHaveTextContent("alpha");
    // Chat notice never allows approving directly; it leads to the project page.
    expect(screen.queryByTestId("project-claude-allow-alpha")).toBeNull();
    await userEvent.click(screen.getByTestId("project-claude-open"));
    expect([ui.view, ui.settingsSection, ui.settingsPage]).toEqual(["preferences", "projects", "projects"]);
  });

  it("shows a notice card in chat when waiting and clears it once entries are answered", async () => {
    daemon.state.projects = [
      {
        id: "shop",
        name: "Shop",
        registered: true,
        scratch: false,
        branch: null,
        pr: null,
        status: "idle",
        currentTask: "",
        activeSubThreads: 0,
        pendingDecisions: 0,
        completed: false,
      },
    ];
    daemon.state.activeProjectId = "shop";
    render(OrcThread);
    const card = await screen.findByTestId("project-claude-notice");
    expect(screen.getByTestId("orc-stream").contains(card)).toBe(true);
    await projectClaude.answer("shop", "mcp:.mcp.json:alpha", "aaaa1111bbbb2222cccc3333dddd4444", true);
    await projectClaude.answer(
      "shop",
      "plugin:.claude/settings.json:lint@team",
      "99998888777766665555444433332222",
      false,
    );
    await waitFor(() => expect(screen.queryByTestId("project-claude-notice")).toBeNull());
  });

  it("fails closed on unknown entry states and renders both English and Arabic", async () => {
    const normalized = normalizeProjectClaude({
      project_id: "shop",
      state: "unknown_future_state",
      waiting: false,
      entries: [{ id: "e1", kind: "mcp_server", name: "s", named_in: ".mcp.json", digest: "d", state: "mystery", answerable: true }],
    });
    expect(normalized.state).toBe("asked");
    expect(normalized.entries[0]?.state).toBe("asked");

    for (const locale of ["en", "ar"] as const) {
      i18n.setExperimental(["arabic"]);
      i18n.setLocale(locale);
      const words = locale === "ar" ? ar : en;
      const view = render(ProjectClaudeExtensions, { props: { projectId: "shop" } });
      expect(await screen.findByTestId("project-claude-shop")).toHaveTextContent(words["projectClaude.title"]);
      view.unmount();
    }
  });
});
