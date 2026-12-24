import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { en } from "../../i18n/catalog.en";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState, recordRepoDiscovery, repoSearchEnd } from "../../stores/reducer";
import ProjectRepos from "./ProjectRepos.svelte";

beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const WEB = { name: "web", path: "/p/web", default_branch: "main", remote_url: "https://example.test/web.git", state: "active" };
const API = { name: "api", path: "/p/services/api", default_branch: "", remote_url: "", state: "missing" };

function host(replies: Partial<Record<DaemonOp["op"], (op: DaemonOp) => unknown>>) {
  const calls: DaemonOp[] = [];
  vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    calls.push(op);
    const reply = replies[op.op];
    if (!reply) return {} as never;
    return reply(op) as never;
  });
  return calls;
}

it("lists each repository with its branch, remote and state, and offers Remove only for active ones", async () => {
  host({ project_repos_list: () => ({ repos: [WEB, API] }) });
  render(ProjectRepos, { projectId: "p" });
  const rows = await screen.findAllByTestId("project-repo");
  expect(rows.map((r) => r.dataset["state"])).toEqual(["active", "missing"]);
  expect(rows[0]).toHaveTextContent("main");
  expect(rows[0]).toHaveTextContent(en["repos.hasRemote"]);
  expect(rows[1]).toHaveTextContent(en["repos.localOnly"]);
  expect(rows[1]).toHaveTextContent(en["repos.missing"]);
  expect(screen.getByTestId("project-repo-remove-web")).toBeEnabled();
  expect(screen.queryByTestId("project-repo-remove-api")).toBeNull();
});

it.each([
  ["active", en["repos.present"], true],
  ["excluded", en["repos.removed"], false],
  ["missing", en["repos.missing"], false],
  ["something-new", en["repos.missing"], false],
])("a repository in state %s shows its status, and Remove only when present", async (state, words, removable) => {
  host({ project_repos_list: () => ({ repos: [{ ...WEB, state }] }) });
  render(ProjectRepos, { projectId: "p" });
  expect(await screen.findByTestId("project-repo-status")).toHaveTextContent(words);
  expect(Boolean(screen.queryByTestId("project-repo-remove-web"))).toBe(removable);
});

it.each([
  ["completed", "changed", en["repos.none"]],
  ["completed", "failed", en["repos.searchFailed"]],
  ["cancelled", "", en["repos.searchFailed"]],
])("an empty list says nothing was found only after a search looked (%s, %s)", async (status, outcome, words) => {
  host({
    project_repos_list: () => ({ repos: [] }),
    project_repos_discover: () => ({ skipped: false, workflow_id: "wf", status, steps: { report: { outcome } } }),
  });
  render(ProjectRepos, { projectId: "p" });
  // Nothing has searched this project yet, so nothing is claimed about it.
  expect(await screen.findByTestId("project-repos-empty")).toHaveTextContent(en["repos.notSearched"]);
  expect(screen.getByTestId("project-repos-scan")).toBeEnabled();
  await fireEvent.click(screen.getByTestId("project-repos-scan"));
  await waitFor(() => expect(screen.getByTestId("project-repos-empty")).toHaveTextContent(words));
});

it("an empty list during a search says only that it is going", async () => {
  host({
    project_repos_list: () => ({ repos: [] }),
    project_repos_discover: () => ({ skipped: false, workflow_id: "wf", status: "waiting", steps: {} }),
  });
  render(ProjectRepos, { projectId: "p" });
  await fireEvent.click(await screen.findByTestId("project-repos-scan"));
  expect(await screen.findByTestId("project-repos-pending")).toHaveTextContent(en["repos.waiting"]);
  expect(screen.queryByTestId("project-repos-empty")).toBeNull();
});

it("a failed read shows a fixed line, not the raw reply and not an alert", async () => {
  vi.spyOn(daemon, "call").mockRejectedValue(new Error("Socket closed"));
  render(ProjectRepos, { projectId: "p" });
  expect(await screen.findByTestId("project-repos-unavailable")).toHaveTextContent(en["repos.unavailable"]);
  expect(screen.queryByText("Socket closed")).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
});

it("Scan again runs the shared flow as a person request and reports a scan that stopped early", async () => {
  let listed = [WEB];
  const calls = host({
    project_repos_list: () => ({ repos: listed }),
    project_repos_discover: () => {
      listed = [WEB, { ...API, state: "active" }];
      return { flow_id: "project.repos.discover", skipped: false, steps: { find: { outcome: "found", found: 2, limited: "deadline" }, report: { outcome: "changed" } } };
    },
  });
  render(ProjectRepos, { projectId: "p" });
  await screen.findAllByTestId("project-repo");
  await fireEvent.click(screen.getByTestId("project-repos-scan"));
  await waitFor(() => expect(screen.getAllByTestId("project-repo")).toHaveLength(2));
  expect(calls).toContainEqual({ op: "project_repos_discover", project_id: "p", trigger: "person-request" });
  expect(screen.getByTestId("project-repos-limited")).toHaveTextContent(en["repos.limited"]);
});

it("Scan again when the search flow is not on this computer says so in a plain line, with no alert", async () => {
  host({
    project_repos_list: () => ({ repos: [WEB] }),
    project_repos_discover: () => ({ flow_id: "project.repos.discover", skipped: true, reason: "flow_unavailable", workflow_id: null }),
  });
  render(ProjectRepos, { projectId: "p" });
  await screen.findAllByTestId("project-repo");
  expect(screen.queryByTestId("project-repos-scan-off")).toBeNull();
  await fireEvent.click(screen.getByTestId("project-repos-scan"));
  expect(await screen.findByTestId("project-repos-scan-off")).toHaveTextContent(en["repos.scanOff"]);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.queryByTestId("project-repos-pending")).toBeNull();
  // The list is still shown, and Add by path still works.
  expect(screen.getAllByTestId("project-repo")).toHaveLength(1);
});

it.each([
  ["waiting", en["repos.waiting"]],
  ["running", en["repos.running"]],
  ["escalated", en["repos.running"]],
])("Scan again on a search that is %s says so instead of nothing", async (status, words) => {
  host({
    project_repos_list: () => ({ repos: [WEB] }),
    project_repos_discover: () => ({ flow_id: "project.repos.discover", skipped: false, workflow_id: "wf", status, steps: {} }),
  });
  render(ProjectRepos, { projectId: "p" });
  await screen.findAllByTestId("project-repo");
  await fireEvent.click(screen.getByTestId("project-repos-scan"));
  expect(await screen.findByTestId("project-repos-pending")).toHaveTextContent(words);
});

/** The run `wf` of project `p` ended, as the daemon's event says. */
function runEnded(type: "WORKFLOW.RUN.COMPLETED" | "WORKFLOW.RUN.FAILED" | "WORKFLOW.RUN.CANCELLED") {
  applyStoredEvents(daemon.state, [{ seq: "1", type, payload: {}, tags: [{ key: "workflowId", value: "wf" }, { key: "projectId", value: "p" }],
    event_id: "e1", correlation_id: "c", schema_version: 1, recorded_at: "2026-12-20T12:00:00Z" }], false, []);
}

it.each(["WORKFLOW.RUN.COMPLETED", "WORKFLOW.RUN.FAILED", "WORKFLOW.RUN.CANCELLED"] as const)(
  "a waiting search's line clears when %s arrives, and the list is read again",
  async (type) => {
    let listed = [WEB];
    const calls = host({
      project_repos_list: () => ({ repos: listed }),
      project_repos_discover: () => ({ flow_id: "project.repos.discover", skipped: false, workflow_id: "wf", status: "waiting", steps: {} }),
    });
    render(ProjectRepos, { projectId: "p" });
    await screen.findAllByTestId("project-repo");
    await fireEvent.click(screen.getByTestId("project-repos-scan"));
    expect(await screen.findByTestId("project-repos-pending")).toHaveTextContent(en["repos.waiting"]);
    const reads = calls.filter((op) => op.op === "project_repos_list").length;
    listed = [WEB, { ...API, state: "active" }];
    runEnded(type);
    await waitFor(() => expect(screen.queryByTestId("project-repos-pending")).toBeNull());
    await waitFor(() => expect(screen.getAllByTestId("project-repo")).toHaveLength(2));
    expect(calls.filter((op) => op.op === "project_repos_list")).toHaveLength(reads + 1);
  },
);

it("a search that opening the project started shows as waiting in the list", async () => {
  host({ project_repos_list: () => ({ repos: [WEB] }), project_repos_discover: () => ({ skipped: false, workflow_id: "wf", status: "waiting" }) });
  daemon.state.projects = [
    { id: "p", name: "Shop", scratch: false, registered: true, completed: false, branch: null, pr: null,
      status: "idle", activeSubThreads: 0, pendingDecisions: 0, currentTask: "" },
  ];
  daemon.selectProject("p");
  await waitFor(() => expect(daemon.state.repoDiscovery["p"]).toEqual({ workflowId: "wf", status: "waiting", failed: false }));
  render(ProjectRepos, { projectId: "p" });
  expect(await screen.findByTestId("project-repos-pending")).toHaveTextContent(en["repos.waiting"]);
});

const OFF_REPLY = { flow_id: "project.repos.discover", skipped: true, reason: "flow_unavailable", workflow_id: null };
function refusedAsOff(): never {
  throw Object.assign(new Error("The shared flow is off"), { code: "WORKFLOW.SHARED_FLOW.DISABLED" });
}
function openShop() {
  daemon.state.projects = [
    { id: "p", name: "Shop", scratch: false, registered: true, completed: false, branch: null, pr: null,
      status: "idle", activeSubThreads: 0, pendingDecisions: 0, currentTask: "" },
  ];
  daemon.selectProject("p");
}

it.each([
  ["is not on this computer", () => OFF_REPLY, en["repos.scanOff"]],
  ["has a definition that did not load", refusedAsOff, en["repos.scanDisabled"]],
  ["is turned off in the flow store", () => ({ ...OFF_REPLY, reason: "flow_turned_off", turned_off: "project.repos.discover" }), en["repos.scanTurnedOff"]],
  ["starts flows that nest too deep", () => ({ ...OFF_REPLY, reason: "flow_too_deep", turned_off: null }), en["repos.scanTooDeep"]],
])("when the search flow %s, opening and Scan again say only that, never that nothing was found", async (_, discover, words) => {
  host({ project_repos_list: () => ({ repos: [] }), project_repos_discover: discover });
  openShop();
  render(ProjectRepos, { projectId: "p" });
  expect(await screen.findByTestId("project-repos-scan-off")).toHaveTextContent(words);
  await waitFor(() => expect(screen.queryByText(en["repos.loading"])).toBeNull());
  expect(screen.queryByText(en["repos.none"])).toBeNull();
  await fireEvent.click(screen.getByTestId("project-repos-scan"));
  await waitFor(() => expect(screen.getByTestId("project-repos-scan")).toHaveTextContent(en["repos.scan"]));
  expect(screen.getByTestId("project-repos-scan-off")).toHaveTextContent(words);
  expect(screen.queryByText(en["repos.none"])).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
});

it("a search that runs again clears the off line, and then nothing found is said", async () => {
  let reply: unknown = OFF_REPLY;
  host({ project_repos_list: () => ({ repos: [] }), project_repos_discover: () => reply });
  openShop();
  render(ProjectRepos, { projectId: "p" });
  await screen.findByTestId("project-repos-scan-off");
  reply = { skipped: false, reason: null, workflow_id: "wf", status: "completed", steps: { find: { limited: null } } };
  await fireEvent.click(screen.getByTestId("project-repos-scan"));
  expect(await screen.findByText(en["repos.none"])).toBeVisible();
  expect(screen.queryByTestId("project-repos-scan-off")).toBeNull();
});

it("any other refusal of Scan again is shown as an error, not as a search that is off", async () => {
  host({
    project_repos_list: () => ({ repos: [] }),
    project_repos_discover: () => { throw Object.assign(new Error("The daemon is busy"), { code: "DAEMON.BUSY" }); },
  });
  render(ProjectRepos, { projectId: "p" });
  await fireEvent.click(await screen.findByTestId("project-repos-scan"));
  expect(await screen.findByRole("alert")).toHaveTextContent("The daemon is busy");
  expect(screen.queryByTestId("project-repos-scan-off")).toBeNull();
});

it("a finished search shows no pending line", async () => {
  host({
    project_repos_list: () => ({ repos: [WEB] }),
    project_repos_discover: () => ({ skipped: false, status: "completed", steps: { find: { limited: null } } }),
  });
  render(ProjectRepos, { projectId: "p" });
  await screen.findAllByTestId("project-repo");
  await fireEvent.click(screen.getByTestId("project-repos-scan"));
  await waitFor(() => expect(screen.getByTestId("project-repos-scan")).toHaveTextContent(en["repos.scan"]));
  expect(screen.queryByTestId("project-repos-pending")).toBeNull();
});

it("a full scan shows no early-stop line", async () => {
  host({
    project_repos_list: () => ({ repos: [WEB] }),
    project_repos_discover: () => ({ steps: { find: { outcome: "found", found: 1, limited: null } } }),
  });
  render(ProjectRepos, { projectId: "p" });
  await screen.findAllByTestId("project-repo");
  await fireEvent.click(screen.getByTestId("project-repos-scan"));
  await waitFor(() => expect(screen.getByTestId("project-repos-scan")).toHaveTextContent(en["repos.scan"]));
  expect(screen.queryByTestId("project-repos-limited")).toBeNull();
});

it("Remove sends the repository's name and reloads", async () => {
  let listed = [WEB];
  const calls = host({
    project_repos_list: () => ({ repos: listed }),
    project_repos_remove: () => { listed = [{ ...WEB, state: "excluded" }]; return { removed: "web" }; },
  });
  render(ProjectRepos, { projectId: "p" });
  await fireEvent.click(await screen.findByTestId("project-repo-remove-web"));
  expect(await screen.findByText(en["repos.removed"])).toBeVisible();
  expect(calls).toContainEqual({ op: "project_repos_remove", project_id: "p", name: "web" });
});

it.each([
  ["PROJECT.REPO_OUTSIDE", en["repos.outside"]],
  ["PROJECT.NOT_REPO_ROOT", en["repos.notRepo"]],
])("a refused add with %s explains it in words and keeps the typed path", async (code, text) => {
  host({
    project_repos_list: () => ({ repos: [] }),
    project_repos_add: () => { throw Object.assign(new Error("refused"), { code }); },
  });
  render(ProjectRepos, { projectId: "p" });
  const input = await screen.findByTestId("project-repos-add-path");
  await fireEvent.input(input, { target: { value: "../elsewhere" } });
  await fireEvent.click(screen.getByTestId("project-repos-add"));
  expect(await screen.findByRole("alert")).toHaveTextContent(text);
  expect(input).toHaveValue("../elsewhere");
});

it("an added repository clears the field and appears after the reload", async () => {
  let listed: (typeof WEB)[] = [];
  const calls = host({
    project_repos_list: () => ({ repos: listed }),
    project_repos_add: () => { listed = [WEB]; return { name: "web" }; },
  });
  render(ProjectRepos, { projectId: "p" });
  const input = await screen.findByTestId("project-repos-add-path");
  expect(screen.getByTestId("project-repos-add")).toBeDisabled();
  await fireEvent.input(input, { target: { value: "  web  " } });
  await fireEvent.click(screen.getByTestId("project-repos-add"));
  expect(await screen.findByTestId("project-repo")).toHaveTextContent("web");
  expect(input).toHaveValue("");
  expect(calls).toContainEqual({ op: "project_repos_add", project_id: "p", path: "web" });
});

it("an answer for a project the view has left is dropped", async () => {
  let release: (v: unknown) => void = () => {};
  vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    if (op.op !== "project_repos_list") return {} as never;
    if (op.project_id === "old") return new Promise((r) => { release = r; }) as never;
    return { repos: [API] } as never;
  });
  const view = render(ProjectRepos, { projectId: "old" });
  await view.rerender({ projectId: "new" });
  expect(await screen.findByTestId("project-repo")).toHaveTextContent("api");
  release({ repos: [WEB] });
  await new Promise((r) => setTimeout(r, 0));
  expect(screen.getAllByTestId("project-repo")).toHaveLength(1);
  expect(screen.queryByText("web")).toBeNull();
});

it("opening a registered project asks the shared flow to look again; a scratch project is left alone", async () => {
  const calls = host({});
  daemon.state.projects = [
    { id: "shop", name: "Shop", scratch: false, registered: true, completed: false, branch: null, pr: null,
      status: "idle", activeSubThreads: 0, pendingDecisions: 0, currentTask: "" },
    { id: "pad", name: "Pad", scratch: true, registered: true, completed: false, branch: null, pr: null,
      status: "idle", activeSubThreads: 0, pendingDecisions: 0, currentTask: "" },
  ];
  daemon.selectProject("shop");
  daemon.selectProject("pad");
  await waitFor(() => expect(calls).toContainEqual({ op: "project_repos_discover", project_id: "shop", trigger: "project-opened" }));
  expect(calls.filter((op) => op.op === "project_repos_discover")).toHaveLength(1);
});

it("the discovery record reads a failed step from the answer's step counts", () => {
  const state = initialDaemonState();
  recordRepoDiscovery(state, "p", { flow_id: "f", workflow_id: "wf", status: "completed", steps: { find: { outcome: "found" }, report: { outcome: "failed" } } });
  expect(state.repoDiscovery["p"]).toEqual({ workflowId: "wf", status: "completed", failed: true });
  expect(repoSearchEnd(state, "p")).toBe("failed");
  recordRepoDiscovery(state, "p", { flow_id: "f", workflow_id: "wf", status: "completed", steps: { report: { outcome: "recorded" } } });
  expect(repoSearchEnd(state, "p")).toBe("done");
});

/** The answer of a search kept until its flow arrives: every start kept for the project. */
const HELD_REPLY = { ...OFF_REPLY, reason: "flow_downloading", held: true, held_id: "held-2", held_ids: ["held-1", "held-2"] };

let startedSeq = 10;
/** A run's start, each its own event (a repeated event id is applied once). */
function started(workflowId: string, definitionId: string) {
  const seq = String(++startedSeq);
  applyStoredEvents(daemon.state, [{ seq, type: "WORKFLOW.RUN.STARTED",
    payload: { workflow_id: workflowId, definition_id: definitionId, project_id: "p", status: "running" },
    tags: [{ key: "workflowId", value: workflowId }, { key: "projectId", value: "p" }],
    event_id: `e${seq}`, correlation_id: "c", schema_version: 1, recorded_at: "2026-12-20T12:00:00Z" }], false, []);
}

it("a search kept until it arrives says so with Cancel, never that nothing was found; Cancel cancels each kept start", async () => {
  const calls = host({ project_repos_list: () => ({ repos: [] }), project_repos_discover: () => HELD_REPLY, held_flow_start_cancel: () => ({ status: "cancelled" }) });
  openShop();
  render(ProjectRepos, { projectId: "p" });
  expect(await screen.findByTestId("project-repos-held")).toHaveTextContent(en["repos.scanHeld"]);
  await waitFor(() => expect(screen.queryByText(en["repos.loading"])).toBeNull());
  expect(screen.queryByTestId("project-repos-empty")).toBeNull();
  expect(screen.queryByTestId("project-repos-scan-off")).toBeNull();
  await fireEvent.click(screen.getByTestId("project-repos-held-cancel"));
  await waitFor(() => expect(screen.queryByTestId("project-repos-held")).toBeNull());
  expect(calls.filter((op) => op.op === "held_flow_start_cancel")).toEqual([
    { op: "held_flow_start_cancel", workflow_id: "held-1" },
    { op: "held_flow_start_cancel", workflow_id: "held-2" },
  ]);
  expect(daemon.state.repoSearchHeld).toEqual({});
  expect(screen.queryByRole("alert")).toBeNull();
});

it("Cancel of a kept search that started or is gone meanwhile clears the line without an error", async () => {
  const refused = (code: string) => () => { throw Object.assign(new Error("not kept"), { code }); };
  let answer = refused("WORKFLOW.HELD_START.STARTED");
  host({ project_repos_list: () => ({ repos: [] }), project_repos_discover: () => HELD_REPLY, held_flow_start_cancel: () => { const a = answer; answer = refused("WORKFLOW.HELD_START.GONE"); return a(); } });
  openShop();
  render(ProjectRepos, { projectId: "p" });
  await fireEvent.click(await screen.findByTestId("project-repos-held-cancel"));
  await waitFor(() => expect(screen.queryByTestId("project-repos-held")).toBeNull());
  expect(screen.queryByRole("alert")).toBeNull();
});

it("a kept search's line clears as soon as its run starts, and the search shows as going", async () => {
  host({ project_repos_list: () => ({ repos: [] }), project_repos_discover: () => HELD_REPLY });
  openShop();
  render(ProjectRepos, { projectId: "p" });
  await screen.findByTestId("project-repos-held");
  // Another flow's run in the project changes nothing.
  started("wf-other", "adl.plan");
  expect(screen.getByTestId("project-repos-held")).toBeVisible();
  started("wf-search", "project.repos.discover");
  await waitFor(() => expect(screen.queryByTestId("project-repos-held")).toBeNull());
  expect(await screen.findByTestId("project-repos-pending")).toHaveTextContent(en["repos.running"]);
  expect(daemon.state.repoDiscovery["p"]).toEqual({ workflowId: "wf-search", status: "running", failed: false });
});
