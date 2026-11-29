/**
 * D5-6 performance gates. Budgets are deliberately generous multiples of what
 * the code needs on a laptop so CI stays stable, while still catching an
 * accidental O(n²) or an un-virtualized render.
 */
import { render } from "@testing-library/svelte";
import { createRawSnippet, flushSync } from "svelte";
import { describe, expect, it } from "vitest";
import VirtualStream from "./components/primitives/VirtualStream.svelte";
import { diffTotals, emptyDiff, mergeDiffPage, readerRows, type ReaderRow } from "./inspect/diff";
import type { OrcItem, Project } from "./ipc/types";
import { EventBatcher, type BatcherScheduler } from "./stores/batcher";
import { DaemonStore } from "./stores/daemon.svelte";

const DIFF_LINES = 5_000;
const PAGE_ROWS = 500;

/** One `worktree.diff` page carrying rows [from, to) of a single hunk. */
function diffPage(from: number, to: number, last: boolean): unknown {
  const rows = [];
  for (let i = from; i < to; i++) rows.push({ kind: i % 3 === 0 ? "add" : i % 3 === 1 ? "delete" : "context", old_line: i + 1, new_line: i + 1, text: `line ${i} of a long generated file` });
  return {
    checkpoint_id: "ck-1",
    total_files: 1,
    attribution: { status: "clean", reasons: [] },
    files: [{ path: "src/big.rs", segment: 0, status: "modified", hunks: [{ index: 0, old_start: 1, old_lines: DIFF_LINES, new_start: 1, new_lines: DIFF_LINES, complete: last, rows }] }],
    next_cursor: last ? null : { file: 0, hunk: 0, row: to },
  };
}

describe("5,000-line diff: paging and virtualization", () => {
  it("pages a 5,000-line diff losslessly and fast", () => {
    const t0 = performance.now();
    let model = emptyDiff();
    for (let from = 0; from < DIFF_LINES; from += PAGE_ROWS) {
      model = mergeDiffPage(model, diffPage(from, Math.min(DIFF_LINES, from + PAGE_ROWS), from + PAGE_ROWS >= DIFF_LINES));
    }
    const rows = readerRows(model, null);
    const elapsed = performance.now() - t0;
    expect(model.pages).toBe(DIFF_LINES / PAGE_ROWS);
    expect(model.nextCursor).toBeNull();
    const lines = rows.filter((r) => r.kind === "row");
    expect(lines).toHaveLength(DIFF_LINES);
    expect(new Set(rows.map((r) => r.id)).size).toBe(rows.length);
    const t = diffTotals(model);
    expect(t.additions + t.deletions).toBe(Math.ceil(DIFF_LINES / 3) + Math.ceil((DIFF_LINES - 1) / 3));
    expect(elapsed).toBeLessThan(1_000);
  });

  it("mounts only a bounded window of the 5,000-line reader", () => {
    let model = emptyDiff();
    model = mergeDiffPage(model, diffPage(0, DIFF_LINES, true));
    const rows = readerRows(model, null);
    const row = createRawSnippet<[ReaderRow]>((r) => ({ render: () => `<p>${r().id}</p>` }));
    const t0 = performance.now();
    const { container } = render(VirtualStream<ReaderRow>, { props: { items: rows, row, label: "diff", followTail: false } });
    flushSync();
    const mounted = container.querySelectorAll("[data-row-id]").length;
    expect(mounted).toBeGreaterThan(0);
    expect(mounted).toBeLessThanOrEqual(60);
    expect(performance.now() - t0).toBeLessThan(1_000);
  });
});

describe("rapid workflow switching", () => {
  it("switches between 50 heavy workflows within the 100 ms budget", () => {
    const store = new DaemonStore();
    const projects: Project[] = [];
    const threads: Record<string, OrcItem[]> = {};
    for (let p = 0; p < 50; p++) {
      const id = `wf-${p}`;
      projects.push({ id, name: `Workflow ${p}`, scratch: false, branch: null, pr: null, status: "running", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false } as Project);
      threads[id] = Array.from({ length: 2_000 }, (_, i): OrcItem => ({ kind: "message", id: `${id}-m${i}`, role: i % 2 ? "orc" : "user", author: "orc", text: `message ${i}`, at: i, streaming: false }));
    }
    store.state.projects = projects;
    store.state.threads = threads;
    const samples: number[] = [];
    for (let i = 0; i < 200; i++) {
      const target = `wf-${(i * 7) % 50}`;
      const t0 = performance.now();
      store.selectProject(target);
      const visible = store.activeThread.length + (store.activeProject ? 1 : 0);
      samples.push(performance.now() - t0);
      expect(store.state.activeProjectId).toBe(target);
      expect(visible).toBe(2_001);
    }
    samples.sort((a, b) => a - b);
    const p95 = samples[Math.floor(samples.length * 0.95)] ?? 0;
    expect(p95).toBeLessThan(100);
  });
});

describe("high-frequency event stream batching", () => {
  function manualScheduler(): BatcherScheduler & { fire: () => void; pending: number } {
    let fn: (() => void) | null = null;
    return {
      set: (f) => {
        fn = f;
        return 1;
      },
      clear: () => {
        fn = null;
      },
      fire() {
        const f = fn;
        fn = null;
        f?.();
      },
      get pending() {
        return fn ? 1 : 0;
      },
    };
  }

  it("coalesces 10,000 events per frame into a handful of reactive updates", () => {
    const sched = manualScheduler();
    const batches: number[] = [];
    const b = new EventBatcher<number>((batch) => batches.push(batch.length), { scheduler: sched });
    for (let i = 0; i < 10_000; i++) b.push(i);
    sched.fire();
    expect(batches.reduce((a, n) => a + n, 0)).toBe(10_000);
    // 4,096-event hard cap → at most three synchronous flushes plus one frame flush.
    expect(batches.length).toBeLessThanOrEqual(4);
    expect(b.stats.bursting).toBe(true);
    expect(b.windowMs).toBe(33);
  });

  it("keeps order and stays within one frame of work per window under sustained load", () => {
    const sched = manualScheduler();
    const seen: number[] = [];
    const b = new EventBatcher<number>((batch) => seen.push(...batch), { scheduler: sched });
    const t0 = performance.now();
    let next = 0;
    for (let frame = 0; frame < 120; frame++) {
      for (let i = 0; i < 250; i++) b.push(next++);
      sched.fire();
    }
    expect(seen).toHaveLength(30_000);
    expect(seen.every((v, i) => v === i)).toBe(true);
    expect(b.stats.batches).toBe(120);
    expect(performance.now() - t0).toBeLessThan(1_000);
    // A quiet window ends the burst and returns to 60 Hz batching.
    sched.fire();
    b.drain();
    expect(b.windowMs).toBe(16);
  });
});
