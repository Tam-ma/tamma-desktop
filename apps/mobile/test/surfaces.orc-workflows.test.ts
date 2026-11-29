import { describe, expect, it } from "vitest";

import { DemoHost } from "../src/app/demoHost";
import { demoProjections } from "../src/app/fixtures";
import { AUTONOMY_DIAL } from "../src/contracts/governance";
import type { WorkflowSummary } from "../src/contracts/model";
import { buildDialVM, buildOrcThreadVM, buildThreadListVM, dialEffectLine } from "../src/surfaces/orc";
import { buildDiffReaderVM, buildWorkflowCards, DiffLoader, MAX_HUNK_PAGE_BYTES, prStatus, statePill, stopConfirmation, stopWorkflow } from "../src/surfaces/workflows";
import { demo } from "./support/app";
import { T0 } from "./support/doubles";

async function connected() {
  const app = await demo();
  await app.model.start();
  return app;
}

function threadVM(app: Awaited<ReturnType<typeof demo>>, patch: Partial<Parameters<typeof buildOrcThreadVM>[0]> = {}) {
  const cache = app.model.cache.get();
  return buildOrcThreadVM({
    thread: cache.threads.find((t) => t.id === "thread-retry")!,
    policy: cache.autonomy,
    queue: app.model.ui.get().queue,
    expanded: false,
    mode: "queue",
    draft: "",
    pendingDial: null,
    online: app.model.online,
    ...patch,
  });
}

describe("orc threads", () => {
  it("lists one resident orc thread per project with intervention counts", async () => {
    const app = await connected();
    expect(buildThreadListVM(app.model.cache.get()).map((t) => [t.title, t.interventionCount])).toEqual([
      ["orc · retry-service", 1],
      ["orc · release-notes", 0],
    ]);
  });

  it("collapses silent sub-threads into one line but never hides an intervention card", async () => {
    const app = await connected();
    const collapsed = threadVM(app);
    expect(collapsed.subThreads.summaryLine).toBe("1 silent sub-thread · 1 needs you");
    expect(collapsed.subThreads.cards.map((c) => c.key)).toEqual(["sub-deps"]);
    expect(collapsed.subThreads.cards[0]).toMatchObject({ statusLabel: "needs you", question: "Take v5 (breaking API) or stay on v4.9?" });
    expect(threadVM(app, { expanded: true }).subThreads.cards.map((c) => c.key)).toEqual(["sub-ci", "sub-deps", "sub-lint"]);
  });

  it("sends a prompt straight to orc; once applied it renders from the thread (no duplicate chip)", async () => {
    const app = await connected();
    const item = await app.model.orc.sendPrompt({ threadId: "thread-retry", text: "Also bump the timeout to 30s", mode: "steer", source: "keyboard" });
    expect(item.state).toBe("acked");
    await app.model.syncNow();
    const vm = threadVM(app);
    const mine = vm.messages.filter((m) => m.text === "Also bump the timeout to 30s");
    expect(mine).toHaveLength(1);
    expect(mine[0]!.delivery).toBeNull();
    expect(vm.queueChip).toBeNull();
  });

  it("offline prompts show their honest delivery state and the inline queued chip", async () => {
    const app = await connected();
    await app.setReachable(false);
    await app.model.orc.sendPrompt({ threadId: "thread-retry", text: "queued on the subway", mode: "queue", source: "keyboard" });
    const vm = threadVM(app);
    expect(vm.messages.at(-1)).toMatchObject({ text: "queued on the subway", delivery: "On your phone — will send when connected" });
    expect(vm.queueChip).toBe("1 queued prompt ▸ review");
    expect(vm.composer.send.label).toBe("Queue prompt on this phone");
  });

  it("intervening in a sub-thread is a queued orc command", async () => {
    const app = await connected();
    const item = await app.model.orc.intervene("thread-retry", "sub-deps", "Stay on v4.9 for this release");
    expect(item).toMatchObject({ kind: "orc.subthread.intervene", state: "acked" });
    await app.model.syncNow();
    expect(threadVM(app).subThreads.summaryLine).toBe("2 silent sub-threads");
  });

  it("steer needs an active turn", async () => {
    const app = await connected();
    const cache = app.model.cache.get();
    const idle = buildOrcThreadVM({ thread: cache.threads.find((t) => t.id === "thread-notes")!, policy: cache.autonomy, queue: [], expanded: false, mode: "queue", draft: "x", pendingDial: null, online: true });
    expect(idle.composer.steerMode.disabledReason).toBe("orc has no active turn to steer");
  });
});

describe("Autonomy Dial (70–100)", () => {
  it("binds to the daemon-published range and shows always-escalate ticks", async () => {
    const app = await connected();
    const dial = buildDialVM(app.model.cache.get().autonomy, null, true);
    expect([dial.min, dial.max]).toEqual([AUTONOMY_DIAL.min, AUTONOMY_DIAL.max]);
    expect([dial.min, dial.max]).toEqual([70, 100]);
    expect(dial.slider).toMatchObject({ role: "adjustable", value: { min: 70, max: 100, now: 82 } });
    expect(dial.ticks.find((t) => t.key === "force-push")).toMatchObject({ alwaysHuman: true, at: null });
    expect(dial.effectLine).toBe("autonomy 82 — reviews, staging deploys, force-push escalate");
    expect(dialEffectLine(90, app.model.cache.get().autonomy)).toBe("autonomy 90 — staging deploys, force-push escalate — reviews automated");
  });

  it("edits go through the audited policy command; the value shown is the daemon's", async () => {
    const app = await connected();
    await app.model.setDial(88);
    expect(app.model.cache.get().autonomy.value).toBe(88);
    expect(app.model.ui.get().pendingDial).toBeNull();
    expect(await app.model.orc.setDial(69)).toEqual({ kind: "out-of-range" });
    expect(await app.model.orc.setDial(101)).toEqual({ kind: "out-of-range" });
  });

  it("is disabled offline and while an edit is pending — never optimistic", async () => {
    const app = await connected();
    const policy = app.model.cache.get().autonomy;
    expect(buildDialVM(policy, null, false).slider.disabledReason).toBe("policy edits need a live connection");
    const pending = buildDialVM(policy, 90, true);
    expect(pending.value).toBe(82);
    expect(pending.pendingValue).toBe(90);
    expect(pending.increment.disabled).toBe(true);
    await app.setReachable(false);
    await app.model.setDial(90);
    expect(app.model.ui.get().toast).toMatch(/^Policy not changed — /);
    expect(app.model.cache.get().autonomy.value).toBe(82);
  });
});

describe("workflows & turn diffs", () => {
  const wf = demoProjections(T0).workflows[0]!;

  it("renders live stages, provider chain and PR/CI status", async () => {
    const app = await connected();
    const [card] = buildWorkflowCards(app.model.cache.get(), new Set(["wf-8f2/turn-7"]), T0);
    expect(card).toMatchObject({ title: "Fix flaky retry in CI", providerChain: "claude_work → kimi_k3.1_pro  ⇄ 1", bookmarkCount: 1, pr: { status: "pending", label: "PR #12 · checks running" } });
    expect(card!.stages.map((s) => `${s.icon} ${s.label}`)).toEqual(["● decompose", "● implement", "◐ review", "○ publish"]);
    const green: WorkflowSummary = { ...wf, pr: { number: 12, checks: [{ name: "unit", status: "pass" }] } };
    expect(prStatus(green)).toEqual({ label: "✓ PR #12 checks green", status: "green" });
    const red: WorkflowSummary = { ...wf, pr: { number: 12, checks: [{ name: "unit", status: "pass" }, { name: "e2e", status: "fail" }] } };
    expect(prStatus(red)).toEqual({ label: "✗ PR #12 failed: e2e", status: "failed" });
  });

  it("the live state pill re-keys only on a state change", () => {
    expect(statePill({ ...wf, phase: "publish", progressPercent: 80 }).animationKey).toBe(statePill(wf).animationKey);
    expect(statePill({ ...wf, state: "escalated" }).animationKey).not.toBe(statePill(wf).animationKey);
    expect(buildWorkflowCards({ ...demoProjections(T0), cursor: null, syncedAt: null, workflows: [{ ...wf, progressPercent: null }] }, new Set(), T0)[0]!.phaseLine).toContain("progress unknown");
  });

  it("diff reader is summary-first: no hunk request until a file is expanded, then bounded pages", async () => {
    const host = new DemoHost(demoProjections(T0), () => T0);
    const diff = host.state.diffs[0]!;
    const loader = new DiffLoader(diff, host);
    const summary = buildDiffReaderVM(diff, loader.files, 0, false);
    expect(summary).toMatchObject({ title: "Turn 7 · review fixes · 3 files", totals: "+91 −10" });
    expect(summary.files.every((f) => !f.expanded && f.hunks.length === 0)).toBe(true);
    expect(loader.requests).toEqual([]);

    await loader.toggle("f-retry");
    expect(loader.requests).toEqual([{ fileId: "f-retry", cursor: null, maxBytes: MAX_HUNK_PAGE_BYTES }]);
    expect(MAX_HUNK_PAGE_BYTES).toBe(256 * 1024);
    let reader = buildDiffReaderVM(diff, loader.files, 0, false);
    const file = reader.files.find((f) => f.key === "f-retry")!;
    expect(file.hunks).toHaveLength(1);
    expect(file.hunks[0]!.lines.some((l) => l.kind === "add" && l.gutter.endsWith("+"))).toBe(true);
    expect(file.loadMore?.label).toBe("Load more hunks for src/Retry.cs");

    await loader.loadMore("f-retry");
    await loader.loadMore("f-retry");
    await loader.loadMore("f-retry"); // exhausted: no further request
    expect(loader.requests.map((r) => r.cursor)).toEqual([null, "1", "2"]);
    reader = buildDiffReaderVM(diff, loader.files, 0, true);
    expect(reader.files.find((f) => f.key === "f-retry")!.loadMore).toBeNull();
    expect(reader.bookmark).toMatchObject({ role: "togglebutton", selected: true });
    expect(reader.prevFile.disabledReason).toBe("first file");
  });

  it("refuses an oversize hunk page honestly", async () => {
    const diff = demoProjections(T0).diffs[0]!;
    const loader = new DiffLoader(diff, { fetchHunks: async (r) => ({ fileId: r.fileId, hunks: [], nextCursor: null, bytes: MAX_HUNK_PAGE_BYTES + 1 }) });
    await loader.toggle("f-ci");
    expect(loader.files.get("f-ci")!.error).toMatch(/exceeds the 262144-byte bound/);
  });

  it("bookmarks are per turn", async () => {
    const app = await connected();
    app.model.toggleBookmark("wf-8f2", "turn-7");
    expect(app.model.ui.get().bookmarks.has("wf-8f2/turn-7")).toBe(true);
    app.model.toggleBookmark("wf-8f2", "turn-7");
    expect(app.model.ui.get().bookmarks.size).toBe(0);
  });

  it("stop states its effect, needs a live link and reports the daemon's result", async () => {
    const app = await connected();
    expect(stopConfirmation(wf).body).toMatch(/^Worktree is kept; resume is supported\./);
    expect(await stopWorkflow(app.model.commands, "wf-8f2", false)).toEqual({ kind: "unreachable", reason: "workstation unreachable — stop was not sent" });
    expect(await stopWorkflow(app.model.commands, "wf-8f2", true)).toMatchObject({ kind: "receipt", receipt: { status: "applied" } });
    const again = await stopWorkflow(app.model.commands, "wf-nope", true);
    expect(again).toMatchObject({ kind: "receipt", receipt: { status: "rejected", reason: "unknown workflow wf-nope" } });
  });
});
