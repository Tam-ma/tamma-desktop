// D5-4 / D5-5 / D9-4 domain logic against the demo daemon's tammad-shaped
// responses: paged diff merging, restore guard, PR/CI/stack normalisers,
// revision-bound comments, PTY scrollback + lease, thread tree actions,
// config provenance/validation, routing dry run and the legacy importer.
import { describe, expect, it } from "vitest";
import { normalizeImport, normalizeImportStatus, normalizeProvenance, normalizeResolved, normalizeSimulation, normalizeValidation, diagnosticsByLine, reauthProgress } from "../config/layers";
import { decodeB64, encodeB64 } from "../ipc/daemon-ops";
import { demoSnapshot } from "../../test/fixtures/demo-data";
import { DEMO_TOML, DemoOps } from "../../test/fixtures/demo-ops";
import { actionsFor, flatten, normalizeTree, panels, rootsOf } from "../threads/tree";
import { cwdLabel, heldExpiresIn, leaseState, normalizeGrant, normalizeOutput, normalizeTerminals, ScrollbackRing, shouldRenew, stripAnsi } from "../terminal/session";
import { diffTotals, emptyDiff, mergeDiffPage, readerRows } from "./diff";
import {
  checkpointFromEvent,
  formatWorktreeSize,
  groupWorktreesByProject,
  isStale,
  normalizeChecks,
  normalizePr,
  normalizeStack,
  normalizeWorktrees,
  postable,
  restoreGuard,
  rollup,
  shortWorktreeBranch,
  type Checkpoint,
} from "./pr";

const NOW = Date.UTC(2026, 10, 28, 12);
const ops = () => new DemoOps(() => demoSnapshot(NOW), () => NOW);

describe("D5-4 paged diff", () => {
  it("merges pages without losing or duplicating rows and stops at the end", () => {
    const d = ops();
    let m = emptyDiff("cp-turn-7");
    let guard = 0;
    let cursor = undefined as undefined | { file: number; hunk: number; row: number };
    do {
      m = mergeDiffPage(m, d.handle(cursor ? { op: "diff_page", checkpoint_id: "cp-turn-7", cursor, max_rows: 3 } : { op: "diff_page", checkpoint_id: "cp-turn-7", max_rows: 3 }));
      cursor = m.nextCursor ?? undefined;
    } while (cursor && ++guard < 100);
    const whole = mergeDiffPage(emptyDiff("cp-turn-7"), d.handle({ op: "diff_page", checkpoint_id: "cp-turn-7", max_rows: 2000 }));
    expect(m.pages).toBeGreaterThan(1);
    expect(m.nextCursor).toBeNull();
    expect(diffTotals(m)).toEqual(diffTotals(whole));
    expect(readerRows(m, null).filter((r) => r.kind === "row")).toHaveLength(readerRows(whole, null).filter((r) => r.kind === "row").length);
    // Summary first: every file appears once with its own key.
    expect(new Set(m.files.map((f) => f.key)).size).toBe(m.files.length);
    const first = m.files[0]!;
    expect(readerRows(m, first.key).every((r) => r.kind !== "file" || r.file.key === first.key)).toBe(true);
  });

  it("surfaces uncertain attribution and tolerates junk pages", () => {
    const m = mergeDiffPage(emptyDiff(), ops().handle({ op: "diff_page", checkpoint_id: "cp-turn-5" }));
    expect(m.attribution.clean).toBe(false);
    expect(m.attribution.reasons[0]).toMatch(/base transition/);
    expect(mergeDiffPage(emptyDiff(), { files: [null, { path: 3 }], next_cursor: "x" }).files.length).toBeLessThanOrEqual(1);
  });

  it("guards restore: sealed + active worktree only, bound to its generation", () => {
    const wts = normalizeWorktrees(ops().handle({ op: "worktree_list" }));
    const wt = wts[0]!;
    const cp = (state: string): Checkpoint => ({ id: "c", worktreeId: wt.id, turnId: "1", state, at: NOW, label: "Turn 1", attributionClean: true });
    expect(restoreGuard(null, wt, true).allowed).toBe(false);
    expect(restoreGuard(cp("open"), wt, true).reason).toMatch(/still open/);
    expect(restoreGuard(cp("restored"), wt, true).allowed).toBe(false);
    expect(restoreGuard(cp("sealed"), null, true).reason).toMatch(/not found/);
    expect(restoreGuard(cp("sealed"), { ...wt, ownership: "archived" }, true).allowed).toBe(false);
    expect(restoreGuard(cp("sealed"), wt, true)).toEqual({ allowed: true, reason: null, expectedGeneration: wt.generation });
  });

  it("demo restore rejects a stale generation and accepts the current one", () => {
    const d = ops();
    const gen = normalizeWorktrees(d.handle({ op: "worktree_list" }))[0]!.generation;
    expect(() => d.handle({ op: "checkpoint_restore", checkpoint_id: "cp-turn-7", expected_generation: gen - 1 })).toThrow(/generation/);
    expect(() => d.handle({ op: "checkpoint_restore", checkpoint_id: "cp-turn-7", expected_generation: gen })).not.toThrow();
  });

  it("projects checkpoint events", () => {
    expect(checkpointFromEvent({ checkpoint_id: "c9", worktree_id: "w", turn_id: "9", attribution: { status: "uncertain" } }, NOW)).toMatchObject({ id: "c9", label: "Turn 9", state: "sealed", attributionClean: false });
    expect(checkpointFromEvent({ checkpoint_id: "c9" }, NOW)).toBeNull();
  });

  it("normalizes worktree status, links, sizes, and project grouping", () => {
    const rows = normalizeWorktrees({
      worktrees: [
        {
          worktree_id: "wt-1",
          branch: "refs/heads/tamma/wf/run-1",
          generation: 3,
          ownership_state: "active",
          workflow_id: "run-1",
          dirty: true,
          ahead: 2,
          behind: 1,
          size_bytes: 2048,
          size_approximate: false,
          project_id: "proj-a",
          thread_id: null,
          run_id: "run-1",
          pr_number: 42,
          pr_url: "https://github.com/org/repo/pull/42",
        },
        {
          worktree_id: "wt-2",
          branch: "refs/heads/tamma/wf/th-9",
          generation: 1,
          ownership_state: "active",
          workflow_id: "th-9",
          dirty: false,
          ahead: 0,
          behind: 0,
          size_bytes: 5 * 1024 * 1024,
          size_approximate: true,
          project_id: null,
          thread_id: "th-9",
          run_id: null,
          pr_number: null,
          pr_url: null,
        },
        {
          worktree_id: "wt-missing",
          branch: "",
          generation: 0,
          ownership_state: "missing",
        },
      ],
    });

    expect(rows).toEqual([
      {
        id: "wt-1",
        branch: "refs/heads/tamma/wf/run-1",
        generation: 3,
        ownership: "active",
        dirty: true,
        ahead: 2,
        behind: 1,
        sizeBytes: 2048,
        sizeApproximate: false,
        projectId: "proj-a",
        threadId: null,
        runId: "run-1",
        workflowId: "run-1",
        prNumber: 42,
        prUrl: "https://github.com/org/repo/pull/42",
      },
      {
        id: "wt-2",
        branch: "refs/heads/tamma/wf/th-9",
        generation: 1,
        ownership: "active",
        dirty: false,
        ahead: 0,
        behind: 0,
        sizeBytes: 5 * 1024 * 1024,
        sizeApproximate: true,
        projectId: null,
        threadId: "th-9",
        runId: null,
        workflowId: "th-9",
        prNumber: null,
        prUrl: null,
      },
      {
        id: "wt-missing",
        branch: "",
        generation: 0,
        ownership: "missing",
        dirty: null,
        ahead: null,
        behind: null,
        sizeBytes: null,
        sizeApproximate: false,
        projectId: null,
        threadId: null,
        runId: null,
        workflowId: null,
        prNumber: null,
        prUrl: null,
      },
    ]);

    expect(shortWorktreeBranch("refs/heads/tamma/wf/run-1")).toBe("tamma/wf/run-1");
    expect(shortWorktreeBranch("main")).toBe("main");
    expect(formatWorktreeSize(512, false)).toBe("512 B");
    expect(formatWorktreeSize(2048, false)).toBe("2.0 KB");
    expect(formatWorktreeSize(5 * 1024 * 1024, true)).toBe("~5.0 MB");
    expect(formatWorktreeSize(null, false)).toBeNull();

    const groups = groupWorktreesByProject(
      rows,
      [{ id: "proj-a", name: "Alpha" }, { id: "proj-empty", name: "Empty" }],
      "Other worktrees",
    );
    expect(groups.map((g) => [g.key, g.label, g.rows.map((r) => r.id)])).toEqual([
      ["proj-a", "Alpha", ["wt-1"]],
      ["__unassigned__", "Other worktrees", ["wt-2", "wt-missing"]],
    ]);
  });

  it("normalizes PR, CI rollup, stack layers and binds comments to a revision", () => {
    const d = ops();
    const pr = normalizePr(d.handle({ op: "pr_read", repo: "o/r", number: 2 }))!;
    expect(pr.number).toBe(2);
    expect(pr.blockers.length).toBeGreaterThan(0);
    const ci = normalizeChecks(d.handle({ op: "ci_checks", repo: "o/r", number: 2 }));
    expect(ci.checks).toHaveLength(4);
    expect(rollup(ci.checks)).toBe("pending");
    expect(rollup([{ id: "a", name: "a", state: "failing", attempt: 1, rerunnable: true }, ...ci.checks])).toBe("failing");
    const st = normalizeStack(d.handle({ op: "stack_status", stack_id: "s" }));
    expect(st.layers.map((l) => l.branch)).toHaveLength(3);
    expect(st.layers[1]).toMatchObject({ number: 3, state: "draft", needsRestack: true });
    expect(normalizePr({})).toBeNull();
    const comments = [
      { id: "1", path: "a.ts", line: 3, body: "nit", sha: ci.headSha },
      { id: "2", path: "a.ts", line: 4, body: "old", sha: "0000000" },
      { id: "3", path: "a.ts", line: 5, body: "  ", sha: ci.headSha },
    ];
    expect(isStale(comments[1]!, ci.headSha)).toBe(true);
    expect(postable(comments, ci.headSha).map((c) => c.id)).toEqual(["1"]);
    expect(() => d.handle({ op: "pr_review", repo: "o/r", number: 2, commit_sha: ci.headSha, body: "", comments: [] })).toThrow(/confirmation/);
    expect(d.handle({ op: "pr_review", repo: "o/r", number: 2, commit_sha: ci.headSha, body: "", comments: [{ path: "a.ts", line: 3, body: "nit" }], confirmed: true })).toBeTruthy();
  });
});

describe("D5-5 terminals", () => {
  it("strips escapes and bounds the scrollback ring by lines and bytes", () => {
    expect(stripAnsi("\u001b[32mok\u001b[0m\u0007")).toBe("ok");
    const r = new ScrollbackRing(3, 1_000);
    r.append("a\nb\nc\nd\npartial");
    // Three complete lines are kept, plus the in-progress partial line.
    expect(r.view().map((l) => l.text)).toEqual(["b", "c", "d", "partial"]);
    expect(r.dropped).toBe(1);
    const small = new ScrollbackRing(100, 10);
    small.append("0123456789\nabcdefghij\n");
    expect(small.byteSize).toBeLessThanOrEqual(10);
    small.clear();
    expect(small.size).toBe(0);
  });

  it("reads output pages by cursor and only shows the last cwd segment", () => {
    const d = ops();
    const terms = normalizeTerminals(d.handle({ op: "pty_list" }));
    expect(terms.length).toBe(2);
    expect(cwdLabel("/workspace/tamma-desktop/apps/desktop")).toBe("…/desktop");
    const first = normalizeOutput(d.handle({ op: "pty_read", terminal_id: terms[0]!.id }), decodeB64);
    expect(first.data).toContain("$");
    const again = normalizeOutput(d.handle({ op: "pty_read", terminal_id: terms[0]!.id, cursor: { epoch: first.epoch, offset: first.next } }), decodeB64);
    expect(again.data).toBe("");
    expect(decodeB64(encodeB64("héllo 中文"))).toBe("héllo 中文");
  });

  it("enforces the single-writer lease: held → error with expiry, take over fences the other writer", () => {
    const d = ops();
    const [, held] = normalizeTerminals(d.handle({ op: "pty_list" }));
    expect(leaseState(held!, null, NOW)).toBe("other");
    let err: unknown;
    try {
      d.handle({ op: "pty_lease_acquire", terminal_id: held!.id });
    } catch (e) {
      err = e;
    }
    expect(heldExpiresIn(err)).toBe(24_000);
    const grant = normalizeGrant(d.handle({ op: "pty_lease_acquire", terminal_id: held!.id, takeover: true }), NOW)!;
    expect(grant.tookOver).toBe(true);
    const after = normalizeTerminals(d.handle({ op: "pty_list" })).find((t) => t.id === held!.id)!;
    expect(leaseState(after, grant, NOW)).toBe("mine");
    expect(leaseState(after, grant, NOW + grant.ttlMs + 1)).toBe("expired");
    expect(shouldRenew(grant, NOW + grant.ttlMs / 2)).toBe(true);
    expect(() => d.handle({ op: "pty_write", terminal_id: held!.id, fence: grant.fence - 1, frame: 1, data: "x" })).toThrow(/fence/);
    d.handle({ op: "pty_write", terminal_id: held!.id, fence: grant.fence, frame: 1, data: "ls\r" });
    expect(normalizeOutput(d.handle({ op: "pty_read", terminal_id: held!.id }), decodeB64).data).toContain("README.md");
    expect(d.handle({ op: "pty_lease_release", terminal_id: held!.id })).toEqual({ released: true });
  });
});

describe("D9-4 thread tree & config", () => {
  it("normalizes the tree, flattens with collapse and gates actions", () => {
    const d = ops();
    const { root } = normalizeTree(d.handle({ op: "thread_tree", thread_id: "th-orc" }));
    expect(root?.id).toBe("th-orc");
    const all = flatten(root);
    expect(flatten(root, new Set(["th-orc"]))).toHaveLength(1);
    expect(all.length).toBeGreaterThan(3);
    expect(actionsFor(root!, true)).toEqual({ fork: true, mergeBack: false, cancel: false });
    const finished = all.find((r) => r.node.workState === "completed" && r.node.workspaceMode === "worktree")!.node;
    expect(actionsFor(finished, false)).toMatchObject({ mergeBack: true, cancel: false, fork: false });
    expect(panels(root).some((p) => p.columns.length >= 2)).toBe(true);
    expect(rootsOf(d.handle({ op: "thread_list" }))[0]!.id).toBe("th-orc");
    d.handle({ op: "thread_cancel", thread_id: "th-astra" });
    const again = flatten(normalizeTree(d.handle({ op: "thread_tree", thread_id: "th-orc" })).root);
    expect(again.find((r) => r.node.id === "th-astra")!.node.workState).toBe("cancelled");
  });

  it("validates TOML with line numbers and reports provenance per layer", () => {
    expect(normalizeValidation(ops().handle({ op: "config_validate", content: DEMO_TOML })).valid).toBe(true);
    expect(normalizeValidation(ops().handle({ op: "config_validate", content: DEMO_TOML.replace("autonomy = 75", "autonomy = 0") })).valid).toBe(true);
    const bad = normalizeValidation(ops().handle({ op: "config_validate", content: DEMO_TOML.replace("autonomy = 75", "autonomy = 101") }));
    expect(bad.valid).toBe(false);
    expect(diagnosticsByLine(bad.diagnostics).get(2)?.[0]?.message).toMatch(/autonomy/);
    const p = normalizeProvenance(ops().handle({ op: "config_provenance", path: "autonomy" }));
    expect(p.found).toBe(true);
    expect(p.chain.length).toBeGreaterThan(0);
    expect(p.winning).toBe(p.chain.at(-1)!.layer);
    expect(normalizeResolved(ops().handle({ op: "config_resolve" })).layers).toEqual(["builtin", "global", "repo", "local"]);
  });

  it("walks the routing dry run and marks the selected step", () => {
    const s = normalizeSimulation(ops().handle({ op: "routing_simulate", role: "reviewer" }));
    expect(s.status).toBe("switched");
    expect(s.steps.filter((x) => x.chosen)).toHaveLength(1);
    expect(s.steps.find((x) => x.chosen)!.account).toBe("codex:pro");
    expect(s.steps.find((x) => x.account === "claude:personal")!.nextEligibleAt).toBe(NOW + 30 * 3_600_000);
  });

  it("imports a signed legacy export: dry run → commit → re-auth checklist", () => {
    const d = ops();
    expect(() => d.handle({ op: "import_legacy", archive_path: "/tmp/notes.zip", dry_run: true })).toThrow(/SIGNATURE_INVALID/);
    const dry = normalizeImport(d.handle({ op: "import_legacy", archive_path: "/exports/a.tamma-export", dry_run: true }));
    expect(dry).toMatchObject({ verified: true, dryRun: true, importId: null });
    expect(dry.counts.find((c) => c.kind === "roles")?.count).toBe(6);
    const done = normalizeImport(d.handle({ op: "import_legacy", archive_path: "/exports/a.tamma-export", dry_run: false }));
    expect(done.reauth).toHaveLength(3);
    expect(reauthProgress(done.reauth)).toEqual({ done: 0, total: 3, complete: false });
    d.handle({ op: "import_reauth_complete", requirement_id: done.reauth[0]!.id });
    const st = normalizeImportStatus(d.handle({ op: "import_status" }));
    expect(reauthProgress(st.reauth)).toMatchObject({ done: 1, total: 3 });
  });
});
