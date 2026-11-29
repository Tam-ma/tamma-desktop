import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

import { PRIVACY_STATEMENT as RELAY_PRIVACY } from "@tamma/saqr-protocol/privacy";

import { demoProjections } from "../src/app/fixtures";
import { PROVIDER_QUOTA_RECOVERED_EVENT_TYPE } from "../src/contracts/governance";
import type { MobileCache } from "../src/contracts/model";
import { HOUR_MS } from "../src/core/time";
import { DEFAULT_NOTIFICATION_PREFS } from "../src/push/evaluate";
import type { QueueItem } from "../src/queue/engine";
import { budgetRing, buildQuotasVM, quotaBar } from "../src/surfaces/quotas";
import { buildSettingsVM, privacyVM, queueRow, revokeDevice } from "../src/surfaces/settings";
import { connectionIndicator } from "../src/transport/connectionView";
import { demo } from "./support/app";
import { T0 } from "./support/doubles";

const cache = (): MobileCache => ({ ...demoProjections(T0), cursor: { storeId: "s", seq: 0 }, syncedAt: T0 });

describe("Quotas & cost", () => {
  it("renders 5h / weekly / monthly bars per account in chain order", () => {
    const vm = buildQuotasVM(cache(), T0);
    expect(vm.accounts.map((a) => a.name)).toEqual(["claude_work", "kimi_k3.1_pro", "codex_pro"]);
    for (const a of vm.accounts) expect(a.bars.map((b) => b.tier)).toEqual(["5h", "weekly", "monthly"]);
    const claude = vm.accounts[0]!;
    expect(claude).toMatchObject({ accentToken: "account1", state: "exhausted", stateIcon: "⊘" });
    expect(claude.bars.map((b) => b.state)).toEqual(["exhausted", "ok", "unknown"]);
    expect(vm.accounts[1]!.bars[2]).toMatchObject({ state: "approaching", valueText: "91%" });
    expect(vm.accounts[1]!.inUseLabel).toBe("in use by wf-8f2");
  });

  it("unknown is hatched — never rendered as zero, even when the window is missing entirely", () => {
    const missing = buildQuotasVM(cache(), T0).accounts[2]!.bars[2]!; // codex has no monthly window
    expect(missing).toMatchObject({ state: "unknown", fillPercent: null, valueText: "unknown" });
    expect(quotaBar("a", "weekly", { tier: "weekly", usedPercent: null, resetsAt: null, provenance: null }, 0)).toMatchObject({ fillPercent: null, accessibilityLabel: "weekly quota unknown" });
    expect(quotaBar("a", "weekly", { tier: "weekly", usedPercent: 0, resetsAt: null, provenance: "upstream_probe" }, 0)).toMatchObject({ fillPercent: 0, valueText: "0%", state: "ok" });
  });

  it("shows the PROVIDER.QUOTA.RECOVERED badge for a recent recovery only", () => {
    const vm = buildQuotasVM(cache(), T0);
    expect(vm.accounts[2]!.recoveredBadge).toEqual({ eventType: "PROVIDER.QUOTA.RECOVERED", label: "quota recovered 20m ago" });
    expect(PROVIDER_QUOTA_RECOVERED_EVENT_TYPE).toBe("PROVIDER.QUOTA.RECOVERED");
    expect(buildQuotasVM(cache(), T0 + 48 * HOUR_MS).accounts[2]!.recoveredBadge).toBeNull();
  });

  it("renders the failover trail with handoff inspect and deep-link focus", () => {
    const [notice] = buildQuotasVM(cache(), T0, "fo-1").failovers;
    expect(notice).toMatchObject({ line: "⇄ claude_work → kimi_k3.1_pro", reason: "quota window exhausted", statusLabel: "completed", focused: true });
    expect(notice!.inspect?.label).toBe("Inspect context handoff hs_9c1");
  });

  it("BudgetRing splits spend by provenance: actual, estimated, imputed", () => {
    const ring = budgetRing({ period: "week", capCents: 2000, spendCents: { actual: 810, estimated: 330, imputed: 100 } });
    expect(ring).toMatchObject({ state: "ok", percent: 62, centerText: "$12.40", periodCaption: "62% of $20.00 this week" });
    expect(ring.segments.map((s) => s.label)).toEqual(["actual $8.10", "estimated $3.30", "imputed $1.00"]);
    expect(ring.accessibilityLabel).toBe("budget 12 dollars 40 of 20 dollars this week, 62 percent; actual 8 dollars 10, estimated 3 dollars 30, imputed 1 dollars");
    expect(budgetRing({ period: "day", capCents: 1000, spendCents: { actual: 900, estimated: 0, imputed: 0 } }).state).toBe("approaching");
    expect(budgetRing({ period: "month", capCents: 1000, spendCents: { actual: 900, estimated: 200, imputed: 0 } }).state).toBe("exceeded");
  });
});

describe("Settings & pairing", () => {
  it("renders the relay privacy statement verbatim from apps/relay, versioned", () => {
    const p = privacyVM();
    expect(p.heading).toBe("What the relay can see: timing, sizes, counts");
    expect(p.version).toBe(`Relay privacy statement v${RELAY_PRIVACY.version} · effective ${RELAY_PRIVACY.effective}`);
    expect(p.summary).toBe(RELAY_PRIVACY.summary);
    expect(p.sections.map((s) => s.items)).toEqual([RELAY_PRIVACY.canSee, RELAY_PRIVACY.cannotSee, RELAY_PRIVACY.retention, RELAY_PRIVACY.limits]);
    const md = readFileSync(resolve(import.meta.dirname, "../../relay/PRIVACY.md"), "utf8");
    expect(md).toContain(`Version: ${RELAY_PRIVACY.version}`);
  });

  it("builds the full settings surface: route indicator, devices, toggles, voice, queue", async () => {
    const app = await demo();
    await app.model.start();
    const ui = app.model.ui.get();
    const vm = buildSettingsVM({
      cache: app.model.cache.get(),
      connection: connectionIndicator(ui.connection, app.model.cache.get().syncedAt, 0),
      online: true,
      pairing: ui.pairing,
      notifications: DEFAULT_NOTIFICATION_PREFS,
      voice: ui.voice,
      queue: ui.queue,
      notEditableReason: (i) => app.model.queue.notEditableReason(i),
      nowMs: T0,
    });
    expect(vm.connection.routeLabel).toBe("LAN");
    expect(vm.devices.map((d) => d.label)).toEqual(["Pocket phone (this phone)", "Old tablet"]);
    expect(vm.devices[1]!.detail).toBe("Z3M8·2HTW · seen 3d ago · E2EE Relay");
    expect(vm.notificationToggles.map((t) => [t.role, t.checked])).toEqual(Array(5).fill(["switch", true]));
    expect(vm.voice).toMatchObject({ engineLabel: "On-device transcription only", cloudOptIn: { checked: false } });
    expect(vm.pairing.controls.map((c) => c.label)).toEqual(["Scan pairing QR code"]);
  });

  it("revocation needs the typed device name and a live link, then reports the receipt", async () => {
    const app = await demo();
    await app.model.start();
    const tablet = app.model.cache.get().devices.find((d) => d.label === "Old tablet")!;
    expect(await revokeDevice(app.model.commands, tablet, "old tablet", true)).toEqual({ kind: "confirmation-mismatch" });
    expect(await revokeDevice(app.model.commands, tablet, "Old tablet", false)).toMatchObject({ kind: "unreachable" });
    expect(await revokeDevice(app.model.commands, tablet, "Old tablet", true)).toMatchObject({ kind: "receipt", revokedSelf: false, receipt: { status: "applied" } });
    await app.model.syncNow();
    expect(app.model.cache.get().devices.find((d) => d.id === tablet.id)!.status).toBe("revoked");
  });

  it("queue rows carry honest copy for every state, including relay holds and expiry", () => {
    const base: QueueItem = {
      commandId: "0190f0e2-aaaa-7bbb-8ccc-0123456789ab",
      kind: "orc.prompt",
      payload: { threadId: "t", text: "deploy after green", mode: "queue", source: "keyboard" },
      targetKey: "thread:t",
      expectedRevision: null,
      order: 0,
      createdAt: T0,
      updatedAt: T0,
      state: "queued-local",
      attempts: 0,
      nextAttemptAt: null,
      lastRoute: null,
      receiptId: null,
      failure: null,
      supersededBy: null,
      relayHold: null,
      history: [],
    };
    expect(queueRow(base, null).stateCopy).toBe("On your phone — will send when connected");
    expect(queueRow({ ...base, state: "sending", lastRoute: "relay" }, "already sending").stateCopy).toBe("Sending… via E2EE Relay");
    const held = queueRow({ ...base, state: "sending", lastRoute: "relay", relayHold: { state: "held", expiresAt: T0 + 24 * HOUR_MS, deliveryAttempts: 0 } }, "already sending");
    expect(held.holdNote).toBe("Held by relay until the workstation reconnects (expires 14:02)");
    expect(held.remove.disabled).toBe(false);
    expect(queueRow({ ...base, state: "delivered" }, "x").stateCopy).toBe("Delivered to workstation");
    expect(queueRow({ ...base, state: "acked", receiptId: "rcpt-0009" }, "x").stateCopy).toBe("Applied — receipt rcpt-0009");
    const expired = queueRow({ ...base, state: "failed", failure: { code: "expired-not-delivered", reason: "expired — not delivered", retryable: true, conflict: null } }, "x");
    expect(expired.stateCopy).toBe("Failed: expired — not delivered");
    expect(expired.retry?.label).toBe("Retry orc prompt");
    expect(queueRow({ ...base, state: "superseded" }, "x").stateCopy).toBe("Not sent — a newer prompt replaced it");
    expect(queueRow({ ...base, state: "sending", lastRoute: "lan" }, "x").remove.disabledReason).toBe("in flight — wait for the receipt");
  });
});
