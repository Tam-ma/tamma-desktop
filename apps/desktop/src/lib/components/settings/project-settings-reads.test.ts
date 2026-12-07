import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { demoSnapshot } from "../../../test/fixtures/demo-data";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import NetHostsPanel from "./NetHostsPanel.svelte";
import RepoHygieneChanges from "./RepoHygieneChanges.svelte";

beforeEach(() => Object.assign(daemon.state, initialDaemonState()));
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function projects() {
  const base = demoSnapshot(0).projects.find(p => !p.scratch)!;
  daemon.state.projects = ["one", "two"].map(id => ({ ...base, id, name: id }));
}

it("shows the no-project state without requesting a host list", () => {
  const rpc = vi.spyOn(daemon, "call");
  render(NetHostsPanel);
  expect(screen.getByText("Add a project to see its sites.")).toBeVisible();
  expect(screen.queryByRole("combobox")).toBeNull();
  expect(rpc).not.toHaveBeenCalled();
});

it("ignores a late host list after switching projects", async () => {
  projects();
  let finish!: (value: object) => void;
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op !== "governance_hosts_list") throw new Error("Unexpected request");
    if (op.project_id === "one") return new Promise<object>(done => { finish = done; });
    return { listed: [{ entry_id: "warn", host: "two.example", list: "warn", reason: "redirect" }] };
  });
  render(NetHostsPanel);
  expect(screen.getByRole("status")).toBeVisible();
  await fireEvent.change(screen.getByRole("combobox"), { target: { value: "two" } });
  expect(await screen.findByText("two.example")).toBeVisible();
  finish({ listed: [{ entry_id: "old", host: "one.example" }] });
  await tick();
  expect(screen.queryByText("one.example")).toBeNull();
  expect(screen.getByTestId("net-hosts-listed-row")).toHaveTextContent("two.example");
});

it.each([new Error("Grant declined"), "Grant declined"])("retains the proposed host when a grant is refused", async failure => {
  projects();
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "governance_hosts_list") return {};
    if (op.op === "governance_hosts_grant" && op.project_id === "one" && op.host === "work.example") throw failure;
    throw new Error("Unexpected request");
  });
  render(NetHostsPanel);
  const input = screen.getByTestId("net-hosts-new");
  await fireEvent.input(input, { target: { value: "Work.Example" } });
  await fireEvent.click(screen.getByTestId("net-hosts-add"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Grant declined");
  expect(input).toHaveValue("Work.Example");
  expect(screen.queryByTestId("net-hosts-approved-row")).toBeNull();
});

it.each([new Error("List unavailable"), "List unavailable"])("shows errors reading the selected project's host list", async failure => {
  projects();
  vi.spyOn(daemon, "call").mockRejectedValue(failure);
  render(NetHostsPanel);
  expect(await screen.findByRole("alert")).toHaveTextContent("List unavailable");
  expect(screen.queryByRole("status")).toBeNull();
});

it.each(["resolve", "reject"])("drops a stale repository proposal when its request ends with %s", async outcome => {
  let resolve!: (v: object) => void;
  let reject!: (v: string) => void;
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op !== "repo_hygiene_proposal") throw new Error("Unexpected request");
    if (op.workflow_id === "old") return new Promise<object>((yes, no) => { resolve = yes; reject = no; });
    return { gitignore_added: ["dist/"] };
  });
  const view = render(RepoHygieneChanges, { workflowId: "old" });
  expect(screen.getByText("Loading…")).toBeVisible();
  await view.rerender({ workflowId: "new" });
  expect(await screen.findByTestId("repo-hygiene-rules")).toHaveTextContent("+ dist/");
  if (outcome === "resolve") resolve({ untrack: ["old-path"] });
  else reject("Old read error");
  await tick();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.queryByTestId("repo-hygiene-untrack")).toBeNull();
  expect(screen.getByText("+ dist/")).toBeVisible();
});

it.each([new Error("Read failed"), "Read failed"])("reports a refused repository proposal read", async failure => {
  vi.spyOn(daemon, "call").mockRejectedValue(failure);
  render(RepoHygieneChanges, { workflowId: "one" });
  expect(await screen.findByRole("alert")).toHaveTextContent("Read failed");
  expect(screen.queryByTestId("repo-hygiene-untrack")).toBeNull();
});

it.each([new Error("Keep refused"), "Keep refused"])("leaves a refused file available to keep on retry", async failure => {
  let attempts = 0;
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "repo_hygiene_proposal") return { untrack: ["example.txt"] };
    if (op.op !== "repo_hygiene_keep" || op.path !== "example.txt" || op.workflow_id !== "one") throw new Error("Wrong file");
    if (++attempts === 1) throw failure;
    return {};
  });
  render(RepoHygieneChanges, { workflowId: "one" });
  const keep = await screen.findByTestId("repo-hygiene-keep-0");
  await fireEvent.click(keep);
  expect(await screen.findByRole("alert")).toHaveTextContent("Keep refused");
  expect(screen.getByText("example.txt")).toBeVisible();
  await fireEvent.click(keep);
  await waitFor(() => expect(screen.getByText("Nothing to change.")).toBeVisible());
  expect(screen.queryByRole("alert")).toBeNull();
});
