import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { TransportError } from "../../ipc/transport";
import { daemon } from "../../stores/daemon.svelte";
import StoragePanel from "./StoragePanel.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

const MIB = 1024 * 1024;

const report = (over: Record<string, unknown> = {}) => ({
  measured_at: "2026-12-01T10:30:00Z",
  took_ms: 120,
  total_bytes: 700 * MIB,
  sections: [
    {
      id: "event_store",
      status: "measured",
      kept_forever: true,
      bytes: 300 * MIB,
      rows: [{ id: "database", kind: "event_database", bytes: 300 * MIB, files: 3, durable: true, path: "/state/tamma.db" }],
      detail: {
        events: 12_345,
        growth: { days_7: { events: 210, payload_bytes: 2 * MIB }, days_30: { events: 1_200, payload_bytes: 9 * MIB } },
        families: [
          { family: "PROVIDER_RUN", events: 9_000, payload_bytes: 200 * MIB },
          { family: "WORKFLOW", events: 3_345, payload_bytes: 50 * MIB },
        ],
      },
    },
    {
      id: "worktrees",
      status: "measured",
      kept_forever: false,
      bytes: 300 * MIB,
      rows: [
        { id: "worktree:wt-1", kind: "worktree", label: "tamma/run-1", group: "Shop", bytes: 200 * MIB, files: 9, durable: true, note: "run_active" },
        // A kept row never offers Clear, even if it names an action.
        { id: "worktree:wt-3", kind: "worktree", label: "tamma/run-3", group: "Shop", bytes: 0, files: 0, durable: true, clear_action: "storage.clear.worktree" },
        { id: "worktree:wt-2", kind: "worktree", label: "tamma/run-2", group: "Shop", bytes: 100 * MIB, files: 4, durable: false, note: "run_finished", clear_action: "storage.clear.worktree" },
      ],
    },
    {
      id: "logs",
      status: "measured",
      kept_forever: false,
      bytes: 100 * MIB,
      rows: [{ id: "old_logs", kind: "old_logs", bytes: 100 * MIB, files: 7, durable: false, path: "/state/logs", clear_action: "storage.clear.logs" }],
    },
    { id: "checkpoints", status: "unavailable", kept_forever: false, bytes: 0, rows: [] },
    { id: "context_store", status: "planned", kept_forever: false, bytes: 0, rows: [], detail: { fields: ["live", "archived", "size_cap", "from_a_newer_tamma"] } },
  ],
  ...over,
});

type Reply = (op: DaemonOp) => unknown;

function serve(reply: Reply) {
  const ops: DaemonOp[] = [];
  vi.spyOn(daemon, "request").mockImplementation(async (command, args) => {
    if (command !== "daemon_call" || !("op" in args)) throw new Error(`unexpected ${command}`);
    ops.push(args.op);
    return reply(args.op) as never;
  });
  return ops;
}

it("shows the total, every section and the event store's kept-forever note", async () => {
  serve(() => ({ report: report(), measuring: false }));
  render(StoragePanel);
  const total = await screen.findByTestId("storage-total");
  expect(total).toHaveTextContent("Tamma is using 700 MB");
  expect(screen.getByTestId("storage-measured-at")).toHaveTextContent("Last measured");

  const events = screen.getByTestId("storage-section-event_store");
  expect(within(events).getByTestId("storage-kept-forever")).toHaveTextContent("Kept forever");
  expect(within(events).getByTestId("storage-section-size")).toHaveTextContent("300 MB");
  expect(within(events).getByTestId("storage-event-stats")).toHaveTextContent("12,345");
  expect(within(events).getByTestId("storage-event-stats")).toHaveTextContent("210 events, 2.0 MB");
  expect(within(events).getByTestId("storage-event-stats")).toHaveTextContent("1,200 events, 9.0 MB");
  const families = within(events).getByTestId("storage-event-families");
  expect(within(families).getAllByRole("row").map((r) => r.textContent)).toEqual([
    expect.stringContaining("Kind"),
    expect.stringContaining("PROVIDER_RUN"),
    expect.stringContaining("WORKFLOW"),
  ]);
  // The event store has no Clear anywhere.
  expect(within(events).queryByTestId("storage-clear")).toBeNull();
  expect(within(events).getByTestId("storage-row-event_store/database")).toHaveTextContent("Kept");

  // Worktrees sit under their project; a running one is kept, a finished one can go.
  const wts = screen.getByTestId("storage-section-worktrees");
  expect(within(wts).getByRole("heading", { name: "Shop" })).toBeVisible();
  const active = within(wts).getByTestId("storage-row-worktrees/worktree:wt-1");
  expect(active).toHaveTextContent("Run still going");
  expect(within(active).queryByTestId("storage-clear")).toBeNull();
  expect(within(within(wts).getByTestId("storage-row-worktrees/worktree:wt-3")).queryByTestId("storage-clear")).toBeNull();
  const done = within(wts).getByTestId("storage-row-worktrees/worktree:wt-2");
  expect(done).toHaveTextContent("Run finished");
  expect(within(done).getByRole("button", { name: "Clear tamma/run-2" })).toBeVisible();

  expect(screen.getByTestId("storage-section-checkpoints")).toHaveTextContent("Couldn't be measured right now.");
  const planned = screen.getByTestId("storage-section-context_store");
  expect(planned).toHaveTextContent("Coming soon");
  expect(within(planned).getByTestId("storage-planned-fields")).toHaveTextContent(/Live.*Archived.*Size cap.*from_a_newer_tamma/);
});

it("asks before clearing, showing what goes and how much, and clears only on confirm", async () => {
  const ops = serve((op) => {
    if (op.op === "storage_report") return { report: report(), measuring: false };
    if (op.op === "storage_clear_preview") return { token: "p-1", section: "logs", row: "old_logs", kind: "old_logs", action: "storage.clear.logs", paths: ["/state/logs/a.1", "/state/logs/b.1"], bytes: 100 * MIB, files: 7 };
    if (op.op === "storage_clear") return { bytes_freed: 100 * MIB, items_removed: 2, items_failed: 0 };
    throw new Error(`unexpected ${op.op}`);
  });
  render(StoragePanel);
  const row = await screen.findByTestId("storage-row-logs/old_logs");
  await fireEvent.click(within(row).getByTestId("storage-clear"));
  const confirm = await within(row).findByTestId("storage-confirm");
  expect(confirm).toHaveAttribute("role", "alert");
  expect(confirm).toHaveTextContent("Clear Older logs?");
  expect(confirm).toHaveTextContent("This frees about 100 MB (7 files)");
  expect(within(confirm).getByTestId("storage-confirm-paths")).toHaveTextContent("/state/logs/a.1/state/logs/b.1");
  expect(ops.map((o) => o.op)).toEqual(["storage_report", "storage_clear_preview"]);

  // Cancel clears nothing.
  await fireEvent.click(within(confirm).getByTestId("storage-confirm-cancel"));
  expect(within(row).queryByTestId("storage-confirm")).toBeNull();
  expect(ops.some((o) => o.op === "storage_clear")).toBe(false);

  await fireEvent.click(within(row).getByTestId("storage-clear"));
  await fireEvent.click(await within(row).findByTestId("storage-confirm-go"));
  expect(await within(row).findByTestId("storage-freed")).toHaveTextContent("Freed 100 MB.");
  // The clear names the preview that was shown.
  expect(ops.filter((o) => o.op === "storage_clear")).toEqual([{ op: "storage_clear", section: "logs", row: "old_logs", token: "p-1" }]);
});

it("says what couldn't be removed, and asks for a fresh preview when one is out of date", async () => {
  let answer: () => unknown = () => ({ bytes_freed: 3 * MIB, items_removed: 1, items_failed: 2 });
  serve((op) => {
    if (op.op === "storage_report") return { report: report(), measuring: false };
    if (op.op === "storage_clear_preview") return { token: "p-2", paths: ["/state/logs/a.1"], bytes: 5 * MIB, files: 3 };
    if (op.op === "storage_clear") return answer();
    throw new Error(`unexpected ${op.op}`);
  });
  render(StoragePanel);
  const row = await screen.findByTestId("storage-row-logs/old_logs");
  await fireEvent.click(within(row).getByTestId("storage-clear"));
  await fireEvent.click(await within(row).findByTestId("storage-confirm-go"));
  expect(await within(row).findByTestId("storage-freed")).toHaveTextContent("Freed 3.0 MB. 2 items couldn't be removed and are still there.");

  answer = () => {
    throw new TransportError("STORAGE.PREVIEW_EXPIRED", "preview it again");
  };
  await fireEvent.click(within(row).getByTestId("storage-clear"));
  await fireEvent.click(await within(row).findByTestId("storage-confirm-go"));
  expect(await within(row).findByTestId("storage-clear-error")).toHaveTextContent("This preview is out of date.");
});

it("says so when nothing can go, and explains a refusal", async () => {
  let refuse = false;
  serve((op) => {
    if (op.op === "storage_report") return { report: report(), measuring: false };
    if (op.op === "storage_clear_preview") {
      if (refuse) throw new TransportError("STORAGE.ACTIVE", "an agent is running");
      return { section: "logs", row: "old_logs", paths: [], bytes: 0, files: 0 };
    }
    throw new Error(`unexpected ${op.op}`);
  });
  render(StoragePanel);
  const row = await screen.findByTestId("storage-row-logs/old_logs");
  await fireEvent.click(within(row).getByTestId("storage-clear"));
  const nothing = await within(row).findByTestId("storage-nothing");
  expect(nothing).toHaveTextContent("Nothing here can be cleared right now.");
  expect(within(row).queryByTestId("storage-confirm-go")).toBeNull();
  await fireEvent.click(within(nothing).getByRole("button", { name: "Close" }));
  expect(within(row).queryByTestId("storage-nothing")).toBeNull();

  refuse = true;
  await fireEvent.click(within(row).getByTestId("storage-clear"));
  expect(await within(row).findByTestId("storage-clear-error")).toHaveTextContent("This is in use right now.");
});

it("measures in the background: it polls while measuring and Refresh starts a new one", async () => {
  vi.useFakeTimers();
  let measuring = true;
  const ops = serve((op) => {
    if (op.op === "storage_report") return measuring ? { report: null, measuring: true } : { report: report(), measuring: false };
    if (op.op === "storage_refresh") {
      measuring = true;
      return { measuring: true };
    }
    throw new Error(`unexpected ${op.op}`);
  });
  render(StoragePanel);
  await vi.waitFor(() => expect(screen.getByTestId("storage-refresh")).toBeDisabled());
  expect(screen.getByRole("status")).toHaveTextContent("Measuring for the first time");

  measuring = false;
  await vi.advanceTimersByTimeAsync(2000);
  await vi.waitFor(() => expect(screen.getByTestId("storage-total")).toHaveTextContent("Tamma is using 700 MB"));
  const reads = ops.filter((o) => o.op === "storage_report").length;
  // No more polling once the measurement is in.
  await vi.advanceTimersByTimeAsync(10_000);
  expect(ops.filter((o) => o.op === "storage_report").length).toBe(reads);

  await fireEvent.click(screen.getByTestId("storage-refresh"));
  await vi.waitFor(() => expect(screen.getByTestId("storage-measured-at")).toHaveTextContent("Measuring…"));
  // The last numbers stay on screen while the new measurement runs.
  expect(screen.getByTestId("storage-total")).toHaveTextContent("700 MB");
  measuring = false;
  await vi.advanceTimersByTimeAsync(2000);
  await vi.waitFor(() => expect(screen.getByTestId("storage-measured-at")).not.toHaveTextContent("Measuring…"));
});

it("shows a read failure and recovers on Refresh", async () => {
  let fail = true;
  serve((op) => {
    if (fail) throw new TransportError("DAEMON.NOT_CONNECTED", "offline");
    if (op.op === "storage_refresh") return { measuring: true };
    return { report: report(), measuring: false };
  });
  render(StoragePanel);
  expect(await screen.findByRole("alert")).toHaveTextContent("Couldn't read the sizes.");
  await fireEvent.click(screen.getByTestId("storage-refresh"));
  expect(screen.getByRole("alert")).toBeVisible();
  fail = false;
  await fireEvent.click(screen.getByTestId("storage-refresh"));
  expect(screen.queryByRole("alert")).toBeNull();
});

it("names what a newer Tamma adds by its id, drops malformed entries, and folds long lists", async () => {
  const families = Array.from({ length: 10 }, (_, i) => ({ family: `FAMILY_${i}`, events: 10 - i, payload_bytes: MIB }));
  const base = report();
  const sections = [
    { ...base.sections[0], detail: { ...base.sections[0]!.detail, families: [...families, { events: 1 }] } },
    {
      id: "new_store",
      status: "being_built",
      kept_forever: false,
      bytes: MIB,
      rows: [{ id: "x", kind: "new_kind", label: "acct", bytes: MIB, files: 1, durable: false, clear_action: "storage.clear.new" }, { kind: "no_id" }],
      detail: { fields: [3] },
    },
    { status: "measured" },
    ...base.sections.slice(1),
  ];
  const paths = Array.from({ length: 7 }, (_, i) => `/state/new/${i}`);
  let refusal = new TransportError("STORAGE.NOT_CLEARABLE", "kept");
  serve((op) => {
    if (op.op === "storage_report") return { report: { ...base, sections }, measuring: false };
    if (op.op === "storage_clear_preview") return { paths: [...paths, 7], bytes: MIB, files: 7 };
    if (op.op === "storage_clear") throw refusal;
    throw new Error(`unexpected ${op.op}`);
  });
  render(StoragePanel);

  const table = await screen.findByTestId("storage-event-families");
  expect(within(table).getAllByRole("row")).toHaveLength(1 + 8);
  await fireEvent.click(screen.getByTestId("storage-families-toggle"));
  expect(within(table).getAllByRole("row")).toHaveLength(1 + 10);
  expect(screen.getByTestId("storage-families-toggle")).toHaveTextContent("Show fewer");
  await fireEvent.click(screen.getByTestId("storage-families-toggle"));
  expect(screen.getByTestId("storage-families-toggle")).toHaveTextContent("Show all 10 kinds");

  // An unknown section and kind show their ids; an unknown status reads as not measured.
  const added = screen.getByTestId("storage-section-new_store");
  expect(added).toHaveAttribute("data-status", "unavailable");
  expect(within(added).getByRole("heading", { level: 3 })).toHaveTextContent("new_store");
  expect(within(added).getAllByRole("listitem")).toHaveLength(1);
  const row = within(added).getByTestId("storage-row-new_store/x");
  expect(row).toHaveTextContent("new_kind · acct");
  expect(document.querySelectorAll("section[data-status]")).toHaveLength(6);

  // Long previews list five paths and count the rest; a refused clear says why.
  await fireEvent.click(within(row).getByTestId("storage-clear"));
  const confirm = await within(row).findByTestId("storage-confirm");
  expect(within(confirm).getAllByRole("listitem")).toHaveLength(6);
  expect(within(confirm).getByTestId("storage-confirm-paths")).toHaveTextContent("and 2 more");
  await fireEvent.click(within(confirm).getByTestId("storage-confirm-go"));
  expect(await within(row).findByTestId("storage-clear-error")).toHaveTextContent("This is kept and can't be cleared.");
  refusal = new TransportError("DAEMON.RPC_ERROR", "disk full");
  await fireEvent.click(within(row).getByTestId("storage-clear"));
  await fireEvent.click(await within(row).findByTestId("storage-confirm-go"));
  expect(await within(row).findByTestId("storage-clear-error")).toHaveTextContent("Couldn't clear this.");
});

it("keeps the newest Clear in view: a slower answer for another row is ignored", async () => {
  const answers: { op: DaemonOp; done: (v: unknown) => void; fail: (e: unknown) => void }[] = [];
  serve((op) => {
    if (op.op === "storage_report") return { report: report(), measuring: false };
    return new Promise((done, fail) => answers.push({ op, done, fail }));
  });
  render(StoragePanel);
  const logs = await screen.findByTestId("storage-row-logs/old_logs");
  const wt = screen.getByTestId("storage-row-worktrees/worktree:wt-2");
  const plan = (paths: string[]) => ({ paths, bytes: MIB, files: 1 });

  // A preview answered after another row's Clear was pressed is dropped, success or failure.
  await fireEvent.click(within(logs).getByTestId("storage-clear"));
  await fireEvent.click(within(wt).getByTestId("storage-clear"));
  answers[0]!.done(plan(["/state/logs/a"]));
  answers[1]!.done(plan(["/state/wt"]));
  await within(wt).findByTestId("storage-confirm");
  expect(within(logs).queryByTestId("storage-confirm")).toBeNull();
  await fireEvent.click(within(logs).getByTestId("storage-clear"));
  answers[2]!.done(plan(["/state/logs/a"]));
  await within(logs).findByTestId("storage-confirm");
  await fireEvent.click(within(wt).getByTestId("storage-clear"));
  answers[3]!.fail(new Error("late"));
  await fireEvent.click(within(logs).getByTestId("storage-clear"));
  answers[4]!.done(plan(["/state/logs/a"]));
  await within(logs).findByTestId("storage-confirm");

  // A clear that finishes after another row's Clear was pressed leaves that row's preview open.
  await fireEvent.click(within(logs).getByTestId("storage-confirm-go"));
  await fireEvent.click(within(wt).getByTestId("storage-clear"));
  answers[6]!.done(plan(["/state/wt"]));
  await within(wt).findByTestId("storage-confirm");
  answers[5]!.done({ bytes_freed: MIB, items_removed: 1, items_failed: 0 });
  expect(await within(logs).findByTestId("storage-freed")).toHaveTextContent("Freed 1.0 MB.");
  expect(within(wt).getByTestId("storage-confirm")).toBeVisible();
  // …and a failed one does not take it over either.
  await fireEvent.click(within(wt).getByTestId("storage-confirm-go"));
  await fireEvent.click(within(logs).getByTestId("storage-clear"));
  answers[8]!.done(plan(["/state/logs/a"]));
  await within(logs).findByTestId("storage-confirm");
  answers[7]!.fail(new Error("late"));
  await vi.waitFor(() => expect(within(wt).queryByTestId("storage-clear-error")).toBeNull());
  expect(answers.map((a) => a.op.op)).toEqual([
    "storage_clear_preview", "storage_clear_preview", "storage_clear_preview", "storage_clear_preview", "storage_clear_preview",
    "storage_clear", "storage_clear_preview", "storage_clear", "storage_clear_preview",
  ]);
});

it("stops asking once the page is closed", async () => {
  vi.useFakeTimers();
  let answer!: (v: unknown) => void;
  const ops = serve(() => new Promise((done) => (answer = done)));
  const first = render(StoragePanel);
  first.unmount();
  answer({ report: null, measuring: true });
  await vi.advanceTimersByTimeAsync(10_000);
  expect(ops).toHaveLength(1);

  ops.length = 0;
  vi.mocked(daemon.request).mockResolvedValue({ report: null, measuring: true } as never);
  const second = render(StoragePanel);
  await vi.advanceTimersByTimeAsync(0);
  second.unmount();
  await vi.advanceTimersByTimeAsync(10_000);
  expect(vi.mocked(daemon.request)).toHaveBeenCalledTimes(2);
});

it("a clear names the files that Git ignores before it happens", async () => {
  serve((op) => {
    if (op.op === "storage_report") return { report: report(), measuring: false };
    if (op.op === "storage_clear_preview") return { token: "p-3", paths: ["/state/wt/a"], ignored: [".env", 7], ignored_total: 140, bytes: MIB, files: 3 };
    throw new Error(`unexpected ${op.op}`);
  });
  render(StoragePanel);
  const row = await screen.findByTestId("storage-row-logs/old_logs");
  await fireEvent.click(within(row).getByTestId("storage-clear"));
  const line = await within(row).findByTestId("storage-confirm-ignored");
  expect(line).toHaveTextContent("Files that Git ignores are deleted too: .env");
  // The daemon names the first ones and says how many there are.
  expect(line).toHaveTextContent(/and \d+ more/);
});

it("the copy of a run that didn't finish says so before it goes", async () => {
  serve((op) => {
    if (op.op === "storage_report") {
      const r = report();
      for (const s of r.sections) for (const w of s.rows as { id: string; note?: string }[]) if (w.id === "worktree:wt-2") w.note = "run_unfinished";
      return { report: r, measuring: false };
    }
    if (op.op === "storage_clear_preview") return { token: "p-4", paths: ["/state/wt/2"], note: "run_unfinished", bytes: MIB, files: 3 };
    throw new Error(`unexpected ${op.op}`);
  });
  render(StoragePanel);
  const row = await screen.findByTestId("storage-row-worktrees/worktree:wt-2");
  expect(within(row).getByTestId("storage-note")).toHaveTextContent("Run didn't finish");
  await fireEvent.click(within(row).getByTestId("storage-clear"));
  expect(await within(row).findByTestId("storage-confirm-unfinished")).toHaveTextContent("Its branch stays.");
});

it.each([
  ["STORAGE.UNREADABLE", "Tamma can't read this working copy"],
  ["STORAGE.UNSAVED", "This working copy has unsaved work, so it stays."],
])("a working copy that stays (%s) names its folder and the next step", async (code, text) => {
  serve((op) => {
    if (op.op === "storage_report") {
      const r = report();
      for (const s of r.sections) for (const w of s.rows as { id: string; path?: string }[]) if (w.id === "worktree:wt-2") w.path = "/state/wt/2";
      return { report: r, measuring: false };
    }
    throw new TransportError(code, "kept");
  });
  render(StoragePanel);
  const row = await screen.findByTestId("storage-row-worktrees/worktree:wt-2");
  await fireEvent.click(within(row).getByTestId("storage-clear"));
  const error = await within(row).findByTestId("storage-clear-error");
  expect(error).toHaveTextContent(text);
  expect(error).toHaveTextContent("/state/wt/2");
});
