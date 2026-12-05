import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import ActivityView from "./ActivityView.svelte";

const item = (seq: number, title: string) => ({ id: "item-" + seq, seq: String(seq), at: "2026-01-01",
  project_id: "notes", category: "change", title });
beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.state.projects = [{ registered: true, id: "notes", name: "Notes", scratch: false,
    branch: null, pr: null, status: "idle", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }];
  daemon.state.activeProjectId = "notes";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  daemon.connection.phase = "connected";
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("preserves current activity on a failed older-page read and clears the alert on refresh", async () => {
  let refreshed = false;
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op !== "activity_list") throw new Error("Unexpected read");
    if (op.before_seq) throw new Error("Archive unavailable");
    return { items: [item(4, refreshed ? "Refreshed notes" : "Current notes")], head: "4", has_more: true, next_before_seq: "4" };
  });
  render(ActivityView);
  await fireEvent.click(await screen.findByTestId("activity-load-older"));
  expect(await screen.findByRole("alert")).toBeVisible();
  expect(screen.getByRole("button", { name: "Current notes" })).toBeVisible();
  refreshed = true;
  await fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  expect(await screen.findByRole("button", { name: "Refreshed notes" })).toBeVisible();
  expect(screen.queryByRole("alert")).toBeNull();
});

it("reloads from the current head after ten pages of live activity", async () => {
  const cursors: string[] = [];
  let reads = 0;
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "activity_list") {
      reads++;
      return { items: [item(reads === 1 ? 1 : 15, reads === 1 ? "Before updates" : "Fresh head")], head: reads === 1 ? "1" : "15" };
    }
    if (op.op !== "activity_updates") throw new Error("Unexpected read");
    cursors.push(String(op.after_seq));
    const next = Number(op.after_seq) + 1;
    return { items: [item(next, "Intermediate " + next)], next_after_seq: String(next), has_more: true };
  });
  render(ActivityView);
  expect(await screen.findByRole("button", { name: "Before updates" })).toBeVisible();
  daemon.state.lastSeq = "15";
  expect(await screen.findByRole("button", { name: "Fresh head" })).toBeVisible();
  expect(cursors).toEqual(["1","2","3","4","5","6","7","8","9","10"]);
  expect(screen.queryByText("Intermediate 11")).toBeNull();
});

it("retries from the last confirmed cursor when an update read fails", async () => {
  const cursors: string[] = [];
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "activity_list") return { items: [item(1, "Initial notes")], head: "1" };
    if (op.op !== "activity_updates") throw new Error("Unexpected read");
    cursors.push(String(op.after_seq));
    if (cursors.length === 1) throw new Error("Temporary read failure");
    return { items: [item(3, "Recovered notes")], next_after_seq: "3" };
  });
  render(ActivityView);
  expect(await screen.findByRole("button", { name: "Initial notes" })).toBeVisible();
  daemon.state.lastSeq = "2";
  await waitFor(() => expect(cursors).toEqual(["1"]));
  expect(screen.getByRole("button", { name: "Initial notes" })).toBeVisible();
  daemon.state.lastSeq = "3";
  expect(await screen.findByRole("button", { name: "Recovered notes" })).toBeVisible();
  expect(cursors).toEqual(["1","1"]);
});

it.each(["late page", "late error"] as const)("retains the selected agent's timeline after a previous request returns a %s", async outcome => {
  const facets = { runs: [{ id: "release", label: "Release" }], agents: [{ id: "qa", label: "Reviewer" }] };
  let finish!: () => void;
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op !== "activity_list") throw new Error("Unexpected read");
    if (!op.run_id) return { facets, items: [item(1, "Initial timeline")] };
    if (op.run_id !== "release") throw new Error("Wrong request");
    if (!op.agent) return new Promise((resolve, reject) => {
      finish = () => outcome === "late error" ? reject(new Error("Old read failed")) : resolve({ facets, items: [item(2, "Stale result")] });
    });
    if (op.agent !== "qa") throw new Error("Wrong agent");
    return { facets, items: [{ ...item(3, "Checked release"), agent_label: "Reviewer", detail: "Compared release notes" }] };
  });
  render(ActivityView);
  await screen.findByRole("button", { name: "Initial timeline" });
  await fireEvent.change(screen.getByTestId("activity-run-filter"), { target: { value: "release" } });
  await fireEvent.change(screen.getByTestId("activity-agent-filter"), { target: { value: "qa" } });
  expect(await screen.findByText("Compared release notes")).toBeVisible();
  finish();
  await Promise.resolve();
  expect(screen.getByTestId("activity-list")).toHaveTextContent("Reviewer");
  expect(screen.getByRole("button", { name: "Checked release" })).toBeVisible();
  expect(screen.queryByText("Stale result")).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
});
