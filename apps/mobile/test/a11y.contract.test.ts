import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { describe, expect, it } from "vitest";

import { auditControls, control, MIN_TOUCH_TARGET, rnAccessibilityProps, type Control } from "../src/a11y/controls";
import type { PairingInvitation } from "../src/pairing/qr";
import type { PairingStage } from "../src/pairing/session";
import { DEFAULT_NOTIFICATION_PREFS } from "../src/push/evaluate";
import { buildInboxVM } from "../src/surfaces/inbox";
import { buildDialVM, buildOrcThreadVM, buildThreadListVM } from "../src/surfaces/orc";
import { buildQuotasVM } from "../src/surfaces/quotas";
import { buildPairingVM, buildSettingsVM } from "../src/surfaces/settings";
import { buildDiffReaderVM, buildWorkflowCards, DiffLoader, stopConfirmation } from "../src/surfaces/workflows";
import { connectionIndicator } from "../src/transport/connectionView";
import { demo } from "./support/app";

const device = { deviceId: "device_test_1", jkt: "j".repeat(43), noiseFingerprint: "n".repeat(43) };
const invitation = {} as PairingInvitation; // buildPairingVM reads only the SAS / reason / timestamps
const PAIRING_STAGES: readonly PairingStage[] = [
  { stage: "idle" },
  { stage: "scanned", invitation },
  { stage: "comparing", invitation, device, sas: "7KQ4" },
  { stage: "awaiting-approval", invitation, device, sas: "7KQ4" },
  { stage: "paired", hostId: "h", device, pairedAt: 0 },
  { stage: "failed", reason: "sas-mismatch" },
  { stage: "revoked", hostId: "h", at: 0 },
];

const SRC = resolve(import.meta.dirname, "../src");

/** Every `Control` reachable from a view-model, found structurally. */
function collectControls(value: unknown, out: Control[] = [], seen = new Set<unknown>()): Control[] {
  if (value === null || typeof value !== "object" || seen.has(value)) return out;
  seen.add(value);
  if (value instanceof Map) {
    for (const v of value.values()) collectControls(v, out, seen);
    return out;
  }
  const record = value as Record<string, unknown>;
  if (typeof record["role"] === "string" && typeof record["minTouch"] === "number" && typeof record["label"] === "string") out.push(value as Control);
  for (const v of Object.values(record)) collectControls(v, out, seen);
  return out;
}

async function allSurfaceControls(online: boolean): Promise<Control[]> {
  const app = await demo();
  await app.model.start();
  if (!online) await app.setReachable(false);
  if (!online) await app.model.orc.sendPrompt({ threadId: "thread-retry", text: "queued", mode: "queue", source: "keyboard" });
  const cache = app.model.cache.get();
  const ui = app.model.ui.get();
  const now = app.clock.now();
  const diff = cache.diffs[0]!;
  const loader = new DiffLoader(diff, app.host);
  if (online) {
    await loader.toggle(diff.files[0]!.fileId);
    expect(loader.files.get(diff.files[0]!.fileId)!.pages[0]!.hunks.length).toBeGreaterThan(0);
  }
  const vms: unknown[] = [
    buildInboxVM({ cache, local: ui.cardStates, acknowledged: app.model.inbox.acknowledged, queue: ui.queue, nowMs: now }),
    buildThreadListVM(cache),
    ...cache.threads.map((thread) =>
      buildOrcThreadVM({ thread, policy: cache.autonomy, queue: ui.queue, expanded: true, mode: "steer", draft: "x", pendingDial: null, online: app.model.online }),
    ),
    buildDialVM(cache.autonomy, null, app.model.online),
    buildDialVM(cache.autonomy, 90, app.model.online),
    buildWorkflowCards(cache, ui.bookmarks, now),
    buildDiffReaderVM(diff, loader.files, 0, false),
    stopConfirmation(cache.workflows[0]!),
    buildQuotasVM(cache, now, "fo-1"),
    buildSettingsVM({
      cache,
      connection: connectionIndicator(ui.connection, cache.syncedAt, ui.queue.length),
      online: app.model.online,
      pairing: ui.pairing,
      notifications: DEFAULT_NOTIFICATION_PREFS,
      voice: ui.voice,
      queue: ui.queue,
      notEditableReason: (i) => app.model.queue.notEditableReason(i),
      nowMs: now,
    }),
    ...PAIRING_STAGES.map(buildPairingVM),
  ];
  return vms.flatMap((vm) => collectControls(vm));
}

describe("a11y contract: 44 pt targets, explicit roles and labels", () => {
  for (const online of [true, false]) {
    it(`every control on all five surfaces passes the audit (${online ? "online" : "offline"})`, async () => {
      const controls = await allSurfaceControls(online);
      expect(controls.length).toBeGreaterThan(40);
      expect(auditControls(controls)).toEqual([]);
      for (const c of controls) {
        expect(c.minTouch).toBeGreaterThanOrEqual(MIN_TOUCH_TARGET);
        expect(c.label.trim()).not.toBe("");
      }
      const roles = new Set(controls.map((c) => c.role));
      for (const role of ["button", "switch", "adjustable", "link", "togglebutton"]) expect(roles).toContain(role);
    });
  }

  it("the audit catches each kind of violation", () => {
    const bad: Control[] = [
      control("a", "button", "  "),
      { ...control("b", "button", "Tap"), minTouch: 32 },
      { ...control("c", "button", "Off"), disabled: true },
      control("d", "switch", "Quiet hours"),
      control("e", "adjustable", "Dial"),
    ];
    expect(auditControls(bad).map((v) => v.problem)).toEqual(["missing-label", "touch-target", "disabled-without-reason", "toggle-without-state", "slider-without-value"]);
  });

  it("disabled reasons reach screen readers", () => {
    const props = rnAccessibilityProps(control("x", "button", "Approve", { disabledReason: "offline" }));
    expect(props.accessibilityRole).toBe("button");
    expect(props.accessibilityLabel).toBe("Approve");
    expect(props.accessibilityState).toMatchObject({ disabled: true });
    expect(props.accessibilityHint).toContain("offline");
  });
});

function sourceFiles(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    return statSync(path).isDirectory() ? sourceFiles(path) : /\.(ts|tsx)$/.test(name) ? [path] : [];
  });
}

describe("a11y contract: one Touchable renders every control", () => {
  const RAW_PRESSABLES = /\b(Pressable|TouchableOpacity|TouchableHighlight|TouchableWithoutFeedback|TouchableNativeFeedback|Button)\b/;

  it("no raw react-native pressable is imported outside Touchable.tsx", () => {
    const offenders: string[] = [];
    for (const file of [...sourceFiles(SRC), resolve(SRC, "../App.tsx")]) {
      const rel = relative(SRC, file);
      if (rel === join("components", "Touchable.tsx")) continue;
      const text = readFileSync(file, "utf8");
      for (const m of text.matchAll(/import\s*(?:type\s*)?\{([^}]*)\}\s*from\s*["']react-native["']/g)) {
        if (RAW_PRESSABLES.test(m[1]!)) offenders.push(rel);
      }
    }
    expect(offenders).toEqual([]);
  });

  it("Touchable enforces the 44 pt minimum hit area and spreads the a11y props", () => {
    const text = readFileSync(join(SRC, "components", "Touchable.tsx"), "utf8");
    expect(text).toMatch(/minHeight:\s*MIN_TOUCH_TARGET/);
    expect(text).toMatch(/minWidth:\s*MIN_TOUCH_TARGET/);
    expect(text).toContain("{...rnAccessibilityProps(control)}");
    expect(MIN_TOUCH_TARGET).toBe(44);
  });
});
