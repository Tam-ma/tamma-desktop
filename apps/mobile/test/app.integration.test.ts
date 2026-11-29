import { describe, expect, it, vi } from "vitest";

import { buildInboxVM } from "../src/surfaces/inbox";
import { connectionIndicator } from "../src/transport/connectionView";
import { demo } from "./support/app";

type App = Awaited<ReturnType<typeof demo>>;

const inboxCard = (app: App, id: string) => {
  const ui = app.model.ui.get();
  return buildInboxVM({ cache: app.model.cache.get(), local: ui.cardStates, acknowledged: app.model.inbox.acknowledged, queue: ui.queue, nowMs: app.clock.now() }).cards.find((c) => c.id === id)!;
};

const settled = (app: App) =>
  vi.waitFor(() => {
    expect(app.model.ui.get().queue.every((i) => i.state !== "queued-local" && i.state !== "sending")).toBe(true);
  });

describe("end to end: offline → desktop decides meanwhile → reconnect", () => {
  it("the prompt is applied once, the stale verdict fails honestly with the conflict notice", async () => {
    const app = await demo();
    await app.model.start();
    expect(connectionIndicator(app.model.ui.get().connection, app.model.cache.get().syncedAt, 0).routeLabel).toBe("LAN");

    await app.setReachable(false);
    expect(app.model.online).toBe(false);
    expect(connectionIndicator(app.model.ui.get().connection, app.model.cache.get().syncedAt, 0).routeLabel).toBe("Offline");

    const prompt = await app.model.orc.sendPrompt({ threadId: "thread-retry", text: "Run the flaky test 50x before merging", mode: "queue", source: "keyboard" });
    const verdict = await app.model.inbox.respond("dec-review-r44", { action: "approve" });
    expect(prompt.state).toBe("queued-local");
    expect(verdict.kind).toBe("queued");
    expect(app.model.ui.get().queue.map((i) => i.state)).toEqual(["queued-local", "queued-local"]);

    // Meanwhile, the desktop accepts the same review (first authorized completion wins).
    app.host.resolveElsewhere("dec-review-r44", "desktop");

    await app.setReachable(true);
    await settled(app);

    const [p, d] = app.model.ui.get().queue;
    expect(p).toMatchObject({ kind: "orc.prompt", state: "acked" });
    expect(d).toMatchObject({ kind: "decision.respond", state: "failed", failure: { code: "conflict", retryable: false } });
    expect(inboxCard(app, "dec-review-r44").notice).toEqual({ role: "alert", text: "already decided by desktop at 14:02" });
    expect(app.host.state.decisions.find((x) => x.id === "dec-review-r44")!.resolution).toMatchObject({ by: "desktop" });

    // Idempotency: draining again (a reconnect storm) never re-executes a command.
    await app.model.drainQueue();
    await app.model.drainQueue();
    expect(app.host.executions.get(p!.commandId)).toBe(1);
    expect(app.host.executions.get(d!.commandId)).toBe(1);

    await app.model.syncNow();
    expect(app.model.cache.get().threads.find((t) => t.id === "thread-retry")!.messages.some((m) => m.text === "Run the flaky test 50x before merging")).toBe(true);
  });

  it("the offline queue is durable across an app restart", async () => {
    const first = await demo();
    await first.model.start();
    await first.setReachable(false);
    await first.model.orc.sendPrompt({ threadId: "thread-retry", text: "survive a restart", mode: "queue", source: "voice" });
    expect(first.storage.writes).toBeGreaterThan(0);

    const second = await demo({ storage: first.storage });
    const [item] = second.model.queue.list();
    expect(item).toMatchObject({ state: "queued-local", kind: "orc.prompt", payload: { text: "survive a restart", source: "voice" } });
    await second.model.start();
    await settled(second);
    expect(second.model.queue.get(item!.commandId)!.state).toBe("acked");
  });
});

describe("end to end: content-free wake", () => {
  it("wake → E2EE sync → notifications rendered locally from the cache", async () => {
    const app = await demo();
    await app.model.start();
    app.host.resolveElsewhere("dec-lawh-naming", "desktop");
    const out = await app.model.wake.handle({ wakeCode: "wake_0123456789" });
    expect(out.kind).toBe("rendered");
    const ids = app.notifier.presented.map((n) => n.id);
    expect(ids).toContain("decision:dec-review-r44");
    expect(ids).not.toContain("decision:dec-lawh-naming");
    expect(app.notifier.badge).toBe(2);
  });

  it("a wake while unreachable shows only the honest reconnect notice", async () => {
    const app = await demo();
    await app.model.start();
    await app.setReachable(false);
    expect(await app.model.wake.handle({ wakeCode: "wake_0123456789" })).toEqual({ kind: "sync-failed", reason: "offline" });
    expect(app.notifier.presented.map((n) => n.body)).toEqual(["workstation needs you — reconnect to see details"]);
  });
});
