/**
 * The programs a project's own Git settings name: the project page asks the person about exactly
 * what it shows, and the chat and a stopped run's card say the same and lead there.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { startFailureMessage, TransportError } from "../../ipc/transport";
import type { RunCompletionItem } from "../../ipc/types";
import { gitPrograms, GIT_PROGRAMS_CODE, knownTool, normalizeGitPrograms } from "../../settings/git-programs.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import OrcThread from "../canvas/OrcThread.svelte";
import RunCompletionCard from "../canvas/RunCompletionCard.svelte";
import GitPrograms from "../settings/GitPrograms.svelte";

const asked = {
  project_id: "shop", state: "asked", waiting: true, fingerprint: "f1", answerable: true, changed: [],
  programs: [
    { setting: "filter.git-crypt.clean", value: '"git-crypt" clean', when: "files", missing: false },
    { setting: "core.sshcommand", value: "./tools/ssh.sh", when: "connect", missing: false },
  ],
  named_in: [".git/config"], files: ["tools/ssh.sh"],
};

const failedRun: RunCompletionItem = {
  kind: "completion", id: "c1", workflowId: "wf-1", projectId: "shop", verdict: "not_finished",
  checks: [{ id: "end_state", ok: false, reason: "Tamma stopped: x", code: GIT_PROGRAMS_CODE }],
  askedItems: [], summary: "Tamma stopped: x", nextStep: null, at: 1,
};

describe("the programs a project's Git settings name", () => {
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
    i18n.setLocale("en");
    sent = [];
    reply = asked;
    refuse = false;
    vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
      if (cmd !== "daemon_call") return [] as never;
      const op = (args as { op: DaemonOp }).op;
      sent.push(op);
      if (op.op === "project_git_programs_answer") {
        if (refuse) throw new TransportError("DAEMON.CONFLICT", "look again");
        reply = { ...reply, state: op.use ? "used" : "stopped", waiting: !op.use };
      }
      return (op.op.startsWith("project_git_programs") ? reply : {}) as never;
    });
  });
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    i18n.setExperimental([]);
    i18n.setLocale("en");
    daemon.stop();
  });

  it("says which, when and where, and answers exactly what it shows", async () => {
    render(GitPrograms, { props: { projectId: "shop" } });
    const card = await screen.findByTestId("git-programs-shop");
    for (const text of ["filter.git-crypt.clean", "./tools/ssh.sh", ".git/config", en["gitPrograms.tool.gitCrypt"],
      en["gitPrograms.when.files"], en["gitPrograms.when.connect"], en["gitPrograms.filterHint"]]) {
      expect(card).toHaveTextContent(text);
    }
    await userEvent.click(screen.getByTestId("git-programs-use"));
    expect(sent.at(-1)).toEqual({ op: "project_git_programs_answer", project_id: "shop", fingerprint: "f1", use: true });
    await waitFor(() => expect(card).toHaveAttribute("data-state", "used"));
    // A yes can be taken back.
    await userEvent.click(screen.getByTestId("git-programs-stop"));
    await waitFor(() => expect(card).toHaveAttribute("data-state", "stopped"));
    expect(screen.getByTestId("git-programs-use")).toBeInTheDocument();
  });

  it("shows the new question when it changed before the answer arrived", async () => {
    render(GitPrograms, { props: { projectId: "shop" } });
    await screen.findByTestId("git-programs-shop");
    refuse = true;
    reply = { ...asked, fingerprint: "f2", changed: ["tools/ssh.sh"] };
    await userEvent.click(screen.getByTestId("git-programs-use"));
    expect(await screen.findByTestId("git-programs-changed")).toHaveTextContent("tools/ssh.sh");
    expect(screen.getByRole("alert")).toHaveTextContent("look again");
    refuse = false;
    await userEvent.click(screen.getByTestId("git-programs-use"));
    expect(sent.at(-1)).toMatchObject({ fingerprint: "f2", use: true });
  });

  it("offers no yes for what can't be known", async () => {
    reply = { ...asked, answerable: false, programs: [{ setting: "includeif", value: "x", when: "unknown", missing: false }] };
    render(GitPrograms, { props: { projectId: "shop" } });
    expect(await screen.findByTestId("git-programs-cannot-use")).toHaveTextContent("can't read this setting: \u2068includeif\u2069");
    expect(screen.queryByTestId("git-programs-use")).toBeNull();
    expect(screen.getByTestId("git-programs-stop")).toBeInTheDocument();
  });

  it("writes out what can't be seen, and keeps line breaks and spaces", async () => {
    const value = "tools/a \u202Egnp.sh\u200B;\n  x\t\u3164\u00A0y";
    reply = { ...asked, programs: [{ setting: "filter.a\u2066.clean", value, when: "files", missing: false }] };
    render(GitPrograms, { props: { projectId: "shop" } });
    const line = (await screen.findByTestId("git-programs-list")).querySelector("[dir=ltr]")!;
    expect(line.textContent).toBe("filter.a‹U+2066›.clean = tools/a ‹U+202E›gnp.sh‹U+200B›;\n  x‹U+0009›‹U+3164›‹U+00A0›y");
    expect(line.className).toContain("whitespace-pre-wrap");
  });

  it("says which other version a yes covers", async () => {
    reply = { ...asked, elsewhere: { "tools/ssh.sh": ["side"] } };
    render(GitPrograms, { props: { projectId: "shop" } });
    expect(await screen.findByTestId("git-programs-elsewhere")).toHaveTextContent("\u2068tools/ssh.sh\u2069 is different in \u2068side\u2069");
  });

  it("names the files it can't read, and what to do", async () => {
    reply = { ...asked, answerable: false, unread: ["tools/ssh.sh"] };
    render(GitPrograms, { props: { projectId: "shop" } });
    const why = await screen.findByTestId("git-programs-cannot-use");
    expect(why).toHaveTextContent("\u2068tools/ssh.sh\u2069");
    expect(why).toHaveTextContent("Make them readable");
    expect(screen.queryByTestId("git-programs-use")).toBeNull();
  });

  it("says too many files only when that is the reason", async () => {
    reply = { ...asked, answerable: false };
    const first = render(GitPrograms, { props: { projectId: "shop" } });
    expect(await screen.findByTestId("git-programs-cannot-use")).toHaveTextContent("more project files");
    first.unmount();
    reply = { ...asked, answerable: false, programs: [{ setting: "filter.lfs.clean", value: "git-lfs clean -- %f", when: "files", missing: true }] };
    render(GitPrograms, { props: { projectId: "shop" } });
    await waitFor(() => expect(screen.getByTestId("git-programs-list")).toHaveTextContent("isn't installed"));
    expect(screen.queryByTestId("git-programs-cannot-use")).toBeNull();
  });

  it("is silent for a project that names none", async () => {
    reply = { project_id: "shop", state: "none" };
    render(GitPrograms, { props: { projectId: "shop" } });
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(screen.queryByTestId("git-programs-shop")).toBeNull();
  });

  it("leads from the chat to the project page only when a step stopped", async () => {
    reply = { ...asked, waiting: false };
    const first = render(GitPrograms, { props: { projectId: "shop", notice: true } });
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(screen.queryByTestId("git-programs-notice")).toBeNull();
    first.unmount();
    reply = asked;
    render(GitPrograms, { props: { projectId: "shop", notice: true } });
    expect(await screen.findByTestId("git-programs-notice")).toHaveTextContent("filter.git-crypt.clean");
    // The chat never answers it.
    expect(screen.queryByTestId("git-programs-use")).toBeNull();
    await userEvent.click(screen.getByTestId("git-programs-open"));
    expect([ui.view, ui.settingsSection, ui.settingsPage]).toEqual(["preferences", "projects", "projects"]);
  });

  it("is a card in the chat, and goes once it is answered", async () => {
    daemon.state.projects = [{ id: "shop", name: "Shop", registered: true, scratch: false, branch: null, pr: null, status: "idle", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }];
    daemon.state.activeProjectId = "shop";
    render(OrcThread);
    const card = await screen.findByTestId("git-programs-notice");
    expect(screen.getByTestId("orc-stream").contains(card)).toBe(true);
    await gitPrograms.answer("shop", true);
    await waitFor(() => expect(screen.queryByTestId("git-programs-notice")).toBeNull());
  });

  it.each(["en", "ar"] as const)("explains a stopped run in %s", async (locale) => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale(locale);
    const words = locale === "ar" ? ar : en;
    render(RunCompletionCard, { props: { completion: failedRun } });
    expect(screen.getByTestId("completion-not-finished")).toHaveTextContent(words["gitPrograms.stopped"]);
    const notice = await screen.findByTestId("git-programs-notice");
    expect(notice).toHaveTextContent("./tools/ssh.sh");
    expect(notice).toHaveTextContent(words["gitPrograms.when.files"]);
    expect(notice).toHaveTextContent(words["gitPrograms.openProject"]);
    expect(startFailureMessage(new TransportError(GIT_PROGRAMS_CODE, "x"), "y")).toBe(words["gitPrograms.startRefused"]);
  });

  it("knows a tool only by its own name", () => {
    const tool = (value: string) => knownTool({ setting: "s", value, when: "files", missing: false });
    expect(tool('"git-crypt" smudge')).toBe("gitCrypt");
    expect(tool('"/opt/homebrew/bin/git-crypt" smudge')).toBe("gitCrypt");
    expect(tool("sh git-crypt")).toBeNull();
    expect(tool("git-crypt-x smudge")).toBeNull();
    // An unknown state is a question.
    expect(normalizeGitPrograms({ state: "new", fingerprint: "f" }).state).toBe("asked");
  });
});
