import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { normalizeLawhDecision } from "../../lawh/decisions";
import { reversible } from "../../reversible/actions.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import ReadingRoom from "./ReadingRoom.svelte";

afterEach(() => {
  cleanup();
  reversible.clear();
  vi.restoreAllMocks();
  ui.closeView();
});
it("keeps snoozed and archived cards counted, sorts pins first and filters decided items", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.approvals = [];
  daemon.connection.phase = "connected";
  vi.spyOn(daemon, "refreshDecisions").mockRejectedValue(new Error("offline"));
  vi.spyOn(daemon, "refreshTasks").mockRejectedValue(new Error("offline"));
  reversible.clear();
  daemon.state.decisions = ["pinned", "newer", "archive", "snooze1", "snooze2", "settled"].map(
    (id, i) =>
      normalizeLawhDecision(
        { decisionId: id, status: id === "settled" ? "withdrawn" : "open", wording: { question: id } },
        undefined,
        i,
      )!,
  );
  reversible.perform("archive", "archive", "Archive");
  reversible.perform("pin", "pinned", "Pin");
  reversible.perform("snooze", "snooze1", "First wait", { until: Date.now() + 600000 });
  reversible.perform("snooze", "snooze2", "Second wait", { until: Date.now() + 300000 });
  render(ReadingRoom);
  expect(screen.getByRole("button", { name: /Pending/ })).toHaveTextContent("5");
  expect(
    screen.getByTestId("decision-pinned").compareDocumentPosition(screen.getByTestId("decision-newer")) &
      Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  const snoozed = screen.getByTestId("snoozed-strip");
  expect(snoozed).toHaveTextContent("2 snoozed");
  await fireEvent.click(snoozed);
  expect(screen.getByTestId("decision-snooze1")).toBeVisible();
  await fireEvent.click(screen.getByRole("button", { name: /archived/i }));
  expect(screen.getByTestId("decision-archive")).toBeVisible();
  await fireEvent.click(screen.getByRole("button", { name: /Decided/ }));
  expect(screen.queryByTestId("decision-pinned")).toBeNull();
  expect(screen.getByTestId("decision-settled")).toBeVisible();
  await fireEvent.click(screen.getByRole("button", { name: /^All\s*6/ }));
  expect(screen.getByTestId("decision-settled")).toBeVisible();
  expect(screen.getByTestId("decision-newer")).toBeVisible();
});

it("wakes a snoozed decision at the next clock update and opens the Decisions inspector", async () => {
  vi.useFakeTimers();
  try {
    Object.assign(daemon.state, initialDaemonState());
    daemon.state.decisions = [normalizeLawhDecision({ decisionId: "wake" })!];
    daemon.approvals = [];
    daemon.connection.phase = "idle";
    reversible.perform("snooze", "wake", "Check later", { until: Date.now() + 10000 });
    render(ReadingRoom);
    expect(screen.queryByTestId("decision-wake")).toBeNull();
    await vi.advanceTimersByTimeAsync(30000);
    expect(screen.getByTestId("decision-wake")).toBeVisible();
    expect(screen.queryByTestId("snoozed-strip")).toBeNull();
    await fireEvent.click(screen.getByRole("button", { name: "Open in inspector" }));
    expect(ui.rightTab).toBe("lawh");
  } finally {
    vi.useRealTimers();
  }
});

// Regression guard (fixed on main): previously the empty pending filter's "Show all decisions" action closes the Reading Room.
it("opens the All filter and shows the decided card from the empty Pending filter", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.approvals = [];
  daemon.connection.phase = "idle";
  daemon.state.decisions = [normalizeLawhDecision({ decisionId: "settled", status: "withdrawn" })!];
  ui.openView("inbox");
  render(ReadingRoom);
  await fireEvent.click(screen.getByRole("button", { name: "Show all decisions" }));
  expect(screen.getByRole("button", { name: /^All/ })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByTestId("decision-settled")).toBeVisible();
});

// Regression guard (fixed on main): previously the empty pending filter counts running projects in its snoozed-or-archived message.
it("reports one hidden pending decision when a card is archived and no projects are running", () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.approvals = [];
  daemon.connection.phase = "idle";
  daemon.state.decisions = [normalizeLawhDecision({ decisionId: "hidden" })!];
  reversible.perform("archive", "hidden", "Archived card");
  render(ReadingRoom);
  expect(screen.getByTestId("reading-empty")).toHaveTextContent(/1 decision.*snoozed or archived/);
});
