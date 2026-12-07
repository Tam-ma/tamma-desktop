import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { thisComputer } from "../../shell/add-project-target.svelte";
import AddProjectPrompt from "./AddProjectPrompt.svelte";

const hosts = ["one", "two"].map(accountId => ({ accountId, label: accountId, kind: "gitlab" as const, host: accountId + ".example" }));
beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  vi.spyOn(thisComputer, "projectsRoot").mockResolvedValue({ path: "/fixtures/projects", isDefault: true });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("retries a host-list error, preserves a repository read error, then recovers by switching accounts", async () => {
  vi.spyOn(thisComputer, "cloneHosts").mockRejectedValueOnce("Could not read accounts").mockResolvedValue(hosts);
  vi.spyOn(thisComputer, "hostRepos").mockImplementation(async id => {
    if (id === "one") throw new Error("Account unavailable");
    return ["team/docs"];
  });
  render(AddProjectPrompt, { initial: "host" });
  await fireEvent.click(await screen.findByTestId("add-project-host-retry"));
  expect(await screen.findByTestId("add-project-host-error")).toBeVisible();
  expect(screen.getByTestId("add-project-host-submit")).toBeDisabled();
  await fireEvent.change(screen.getByTestId("add-project-host-select"), { target: { value: "two" } });
  expect(await screen.findByRole("radio", { name: "team/docs" })).toBeVisible();
  expect(screen.queryByTestId("add-project-host-error")).toBeNull();
});

it.each(["resolve", "reject"] as const)("ignores an obsolete repo list when the old account's request ends with %s", async outcome => {
  vi.spyOn(thisComputer, "cloneHosts").mockResolvedValue(hosts);
  let resolve!: (rows: string[]) => void;
  let reject!: (reason: unknown) => void;
  vi.spyOn(thisComputer, "hostRepos").mockImplementation(async id => id === "two" ? ["new/docs"] :
    new Promise<string[]>((yes, no) => { resolve = yes; reject = no; }));
  render(AddProjectPrompt, { initial: "host" });
  const select = await screen.findByTestId("add-project-host-select");
  expect(screen.getByTestId("add-project-host-search")).toBeDisabled();
  await fireEvent.change(select, { target: { value: "two" } });
  expect(await screen.findByRole("radio", { name: "new/docs" })).toBeVisible();
  if (outcome === "resolve") resolve(["old/docs"]);
  else reject("Old host offline");
  await tick();
  expect(screen.queryByTestId("add-project-host-error")).toBeNull();
  expect(screen.getAllByRole("radio").map(r => r.getAttribute("value"))).toContain("new/docs");
  expect(screen.queryByRole("radio", { name: "old/docs" })).toBeNull();
});

it("shows the chosen repository's clone error and its Git install help", async () => {
  vi.spyOn(thisComputer, "cloneHosts").mockResolvedValue(hosts);
  vi.spyOn(thisComputer, "hostRepos").mockResolvedValue(["team/docs"]);
  vi.spyOn(thisComputer, "previewClone").mockResolvedValue({ path: "/fixtures/docs" });
  vi.spyOn(thisComputer, "clone").mockImplementation(async url => {
    if (url !== "https://one.example/team/docs.git") throw new Error("Wrong repository");
    throw Object.assign(new Error("Git is unavailable"), { code: "GIT.NOT_FOUND" });
  });
  render(AddProjectPrompt, { initial: "host" });
  await fireEvent.click(await screen.findByRole("radio", { name: "team/docs" }));
  expect(await screen.findByTestId("add-project-host-preview")).toHaveTextContent("/fixtures/docs");
  await fireEvent.click(screen.getByTestId("add-project-host-submit"));
  expect(await screen.findByTestId("add-project-host-clone-error")).toBeVisible();
  expect(screen.getByRole("radio", { name: "team/docs" })).toBeChecked();
  expect(screen.getByTestId("tool-install-help-git")).toBeVisible();
});
