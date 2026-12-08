import { cleanup, render, screen } from "@testing-library/svelte";
import { flushSync } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import StatusBar from "../components/status/StatusBar.svelte";
import { i18n } from "../i18n/i18n.svelte";
import { normalizeTurnPage } from "../usage/provider-setup";
import {
  AFTER_EVENT_CHECK_MS,
  approvalRecords,
  pendingFromHealth,
  QUIET_CHECK_MS,
  TROUBLE_CHECK_MS,
} from "./approval-records.svelte";
import { daemon } from "./daemon.svelte";
import { initialDaemonState } from "./reducer";

const failing = (waiting: number) => ({
  healthy: false,
  deep: false,
  findings: [{ code: "APPROVAL_RECORDS_PENDING", detail: `${waiting} approval records wait to be written to the store`, healable: false }],
});
const healthy = { healthy: true, deep: false, findings: [] };

/** A live turn page as `provider.turn.events` sends it while the store refuses writes. */
const storeFailedPage = (waiting: number) =>
  normalizeTurnPage({
    turn_id: "t1",
    status: "running",
    next_after_seq: 8,
    events: [
      { seq: 6, event: { type: "text_delta", text: "Working" } },
      { seq: 7, event: { type: "store_write_failed", waiting, error: "database is locked" } },
    ],
  });

/** A stand-in engine whose store can be broken and fixed. */
function engine() {
  const e = { waiting: 0, calls: 0, down: false };
  const check = async () => {
    e.calls += 1;
    if (e.down) throw new Error("link dropped");
    return e.waiting > 0 ? failing(e.waiting) : healthy;
  };
  return { e, check };
}

afterEach(() => {
  cleanup();
  approvalRecords.reset();
  vi.useRealTimers();
  vi.restoreAllMocks();
  i18n.setLocale("en");
  i18n.setExperimental([]);
});

describe("approval records not saved (#590)", () => {
  it("reads the waiting count from the health check, and nothing from what is not an answer", () => {
    expect(pendingFromHealth(failing(3))).toBe(3);
    expect(pendingFromHealth(healthy)).toBe(0);
    expect(pendingFromHealth({ findings: [{ code: "APPROVAL_RECORDS_PENDING", detail: "records wait" }] })).toBeNull();
    expect(pendingFromHealth({ findings: [{ code: "WAL_OVER_PASSIVE_THRESHOLD", detail: "WAL is 9 bytes" }] })).toBe(0);
    expect(pendingFromHealth(null)).toBeUndefined();
    expect(pendingFromHealth({ error: "unknown method" })).toBeUndefined();
  });

  it("keeps the live store_write_failed event and its waiting count", () => {
    const page = storeFailedPage(4);
    expect(page.events[1]).toEqual({ seq: 7, type: "store_write_failed", text: null, storeWriteFailed: { waiting: 4 } });
    approvalRecords.noteTurnEvents(page.events.slice(0, 1));
    expect(approvalRecords.pending).toBe(false);
    approvalRecords.noteTurnEvents(page.events);
    expect(approvalRecords.pending).toBe(true);
    expect(approvalRecords.waiting).toBe(4);
  });

  it("shows the warning when the store fails its writes and clears it once they are written", async () => {
    vi.useFakeTimers();
    const { e, check } = engine();
    const stop = approvalRecords.watch(check);
    await vi.advanceTimersByTimeAsync(0);
    expect(e.calls).toBe(1);
    expect(approvalRecords.pending).toBe(false);

    // The store starts refusing: a running turn says so at once.
    e.waiting = 2;
    approvalRecords.noteTurnEvents(storeFailedPage(2).events);
    expect(approvalRecords.pending).toBe(true);
    // ...and the check comes forward instead of waiting out the quiet interval.
    await vi.advanceTimersByTimeAsync(AFTER_EVENT_CHECK_MS);
    expect(e.calls).toBe(2);
    expect(approvalRecords.waiting).toBe(2);

    // More pile up; while they wait the check runs often.
    e.waiting = 5;
    await vi.advanceTimersByTimeAsync(TROUBLE_CHECK_MS);
    expect(e.calls).toBe(3);
    expect(approvalRecords.waiting).toBe(5);

    // A dropped check says nothing: the warning stays.
    e.down = true;
    await vi.advanceTimersByTimeAsync(TROUBLE_CHECK_MS);
    expect(approvalRecords.pending).toBe(true);

    // The store takes writes again and the queue drains: the next check clears the warning.
    e.down = false;
    e.waiting = 0;
    await vi.advanceTimersByTimeAsync(TROUBLE_CHECK_MS);
    expect(approvalRecords.pending).toBe(false);
    expect(approvalRecords.waiting).toBeNull();

    // Back to the quiet interval.
    const calls = e.calls;
    await vi.advanceTimersByTimeAsync(TROUBLE_CHECK_MS);
    expect(e.calls).toBe(calls);
    await vi.advanceTimersByTimeAsync(QUIET_CHECK_MS);
    expect(e.calls).toBe(calls + 1);
    stop();
  });

  it("finds records already waiting on connecting, and a stale live event goes at the next check", async () => {
    vi.useFakeTimers();
    const { e, check } = engine();
    e.waiting = 7;
    let stop = approvalRecords.watch(check);
    await vi.advanceTimersByTimeAsync(0);
    expect(approvalRecords.pending).toBe(true);
    expect(approvalRecords.waiting).toBe(7);
    // Losing the link stops the checks and the warning with them; reconnecting checks again.
    stop();
    expect(approvalRecords.pending).toBe(false);
    e.waiting = 0;
    stop = approvalRecords.watch(check);
    await vi.advanceTimersByTimeAsync(0);
    // An old event read again after the reconnect: shown, then taken away by the check.
    approvalRecords.noteTurnEvents(storeFailedPage(1).events);
    expect(approvalRecords.pending).toBe(true);
    await vi.advanceTimersByTimeAsync(AFTER_EVENT_CHECK_MS);
    expect(approvalRecords.pending).toBe(false);
    stop();
  });

  it("does not let a check answered before a live event clear it or delay the next check", async () => {
    vi.useFakeTimers();
    let release: (answer: unknown) => void = () => {};
    let calls = 0;
    const check = () => {
      calls += 1;
      return calls === 1 ? Promise.resolve(healthy) : new Promise<unknown>((r) => (release = r));
    };
    const stop = approvalRecords.watch(check);
    await vi.advanceTimersByTimeAsync(0);
    // The quiet round starts a check; the store fails while it is out.
    await vi.advanceTimersByTimeAsync(QUIET_CHECK_MS);
    expect(calls).toBe(2);
    approvalRecords.noteTurnEvents(storeFailedPage(2).events);
    // The old check answers "healthy": stale, so the warning stays...
    release(healthy);
    await vi.advanceTimersByTimeAsync(0);
    expect(approvalRecords.pending).toBe(true);
    expect(approvalRecords.waiting).toBe(2);
    // ...and the next check comes after the event's short delay, not the quiet interval.
    await vi.advanceTimersByTimeAsync(AFTER_EVENT_CHECK_MS);
    expect(calls).toBe(3);
    release(failing(2));
    await vi.advanceTimersByTimeAsync(0);
    expect(approvalRecords.pending).toBe(true);
    stop();
  });
});

describe("status bar warning (#590)", () => {
  beforeEach(() => {
    Object.assign(daemon.state, initialDaemonState());
    daemon.connection.native = false;
    vi.spyOn(daemon, "request").mockResolvedValue(null);
  });

  it("appears while records wait, says how many, and goes when they are saved", () => {
    render(StatusBar);
    expect(screen.queryByTestId("status-approval-records")).toBeNull();

    approvalRecords.applyHealth(failing(3));
    flushSync();
    const warning = screen.getByTestId("status-approval-records");
    expect(warning).toHaveAttribute("role", "status");
    expect(warning).toHaveTextContent("Approvals not saved yet");
    expect(warning).toHaveAttribute("title", "3 answered approvals aren't saved yet. Tamma keeps them and keeps trying; this goes away once they're saved.");

    approvalRecords.applyHealth(healthy);
    flushSync();
    expect(screen.queryByTestId("status-approval-records")).toBeNull();
  });

  it("says one record in the singular", () => {
    render(StatusBar);
    approvalRecords.applyHealth(failing(1));
    flushSync();
    expect(screen.getByTestId("status-approval-records")).toHaveAttribute("title", "1 answered approval isn't saved yet. Tamma keeps it and keeps trying; this goes away once it's saved.");
  });

  it("says it in Arabic, without a count when Tamma gave none", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(StatusBar);
    approvalRecords.applyHealth({ findings: [{ code: "APPROVAL_RECORDS_PENDING", detail: "records wait" }] });
    flushSync();
    const warning = screen.getByTestId("status-approval-records");
    expect(warning).toHaveTextContent("موافقات لم تُحفظ بعد");
    expect(warning.getAttribute("title")).toMatch(/^بعض الموافقات/);
  });
});
