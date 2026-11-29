/**
 * Settings & pairing (UX §3.5): connection route indicator + sync now, QR
 * pairing with SAS compare, paired devices + typed-confirm revocation,
 * notification and voice preferences, the offline queue list, and the
 * versioned relay privacy statement rendered verbatim from `apps/relay`.
 */

import { control, type Control } from "../a11y/controls";
import type { CommandClient } from "../commands/client";
import type { CommandReceipt } from "../commands/kinds";
import { PRIVACY_STATEMENT } from "../contracts/relay";
import type { MobileCache, PairedDevice } from "../contracts/model";
import { formatAge, formatClock } from "../core/time";
import { PAIRING_FAILURE_COPY, type PairingStage } from "../pairing/session";
import { NOTIFICATION_CATEGORIES, type NotificationCategory, type NotificationPrefs } from "../push/evaluate";
import type { QueueItem } from "../queue/engine";
import { QUEUE_STATE_COPY } from "@tamma/saqr-protocol/queue";
import type { ConnectionIndicator } from "../transport/connectionView";
import { CLOUD_DICTATION_PRIVACY_COPY, type VoicePrefs } from "../voice/voicePrompt";

const CATEGORY_LABEL: Readonly<Record<NotificationCategory, string>> = {
  decision: "Decisions",
  escalation: "Escalations",
  "quota-failover": "Quota failovers",
  "pr-ci": "PR & CI checks",
  "workflow-done": "Workflow settled",
};

const ROUTE_LABEL = { lan: "LAN", tailscale: "Tailscale", tunnel: "Cloudflare Tunnel", relay: "E2EE Relay" } as const;

export interface PairingVM {
  readonly stageLabel: string;
  readonly instructions: string;
  readonly sas: string | null;
  readonly controls: readonly Control[];
}

export function buildPairingVM(stage: PairingStage): PairingVM {
  switch (stage.stage) {
    case "idle":
      return { stageLabel: "Not paired", instructions: "On your workstation open Settings → Pair a device, then scan the QR code.", sas: null, controls: [control("pairing:scan", "button", "Scan pairing QR code")] };
    case "scanned":
      return { stageLabel: "Code scanned", instructions: "Creating this device's keys…", sas: null, controls: [control("pairing:cancel", "button", "Cancel pairing")] };
    case "comparing":
      return {
        stageLabel: "Compare codes",
        instructions: `Check that your workstation shows the same code: ${stage.sas.split("").join(" ")}`,
        sas: stage.sas,
        controls: [
          control("pairing:sas-match", "button", `Codes match: ${stage.sas.split("").join(" ")}`),
          control("pairing:sas-mismatch", "button", "Codes do not match", { destructive: true }),
        ],
      };
    case "awaiting-approval":
      return { stageLabel: "Waiting for approval", instructions: `Approve "${stage.sas}" in your workstation's Paired Devices queue.`, sas: stage.sas, controls: [control("pairing:cancel", "button", "Cancel pairing")] };
    case "paired":
      return { stageLabel: "Paired", instructions: `Paired ${formatClock(stage.pairedAt)} · device ${stage.device.deviceId.slice(0, 8)}`, sas: null, controls: [] };
    case "failed":
      return { stageLabel: "Pairing stopped", instructions: PAIRING_FAILURE_COPY[stage.reason], sas: null, controls: [control("pairing:restart", "button", "Start pairing again")] };
    case "revoked":
      return { stageLabel: "Revoked", instructions: "This device was revoked — re-pair to continue.", sas: null, controls: [control("pairing:restart", "button", "Re-pair this device")] };
  }
}

export interface DeviceRowVM {
  readonly key: string;
  readonly label: string;
  readonly detail: string;
  readonly isThisDevice: boolean;
  readonly revoke: Control | null;
}

export interface QueueRowVM {
  readonly key: string;
  readonly kindLabel: string;
  readonly preview: string;
  readonly state: QueueItem["state"];
  readonly stateCopy: string;
  readonly holdNote: string | null;
  readonly edit: Control;
  readonly remove: Control;
  readonly retry: Control | null;
}

export interface PrivacyVM {
  readonly heading: string;
  readonly version: string;
  readonly summary: string;
  readonly sections: readonly { readonly title: string; readonly items: readonly string[] }[];
}

export interface SettingsVM {
  readonly connection: ConnectionIndicator;
  readonly syncNow: Control;
  readonly pairing: PairingVM;
  readonly devices: readonly DeviceRowVM[];
  readonly notificationToggles: readonly Control[];
  readonly quietHours: Control;
  readonly timeSensitive: Control;
  readonly liveActivities: Control;
  readonly voice: { readonly engineLabel: string; readonly cloudOptIn: Control; readonly privacyCopy: string };
  readonly queue: readonly QueueRowVM[];
  readonly privacy: PrivacyVM;
  readonly allControls: readonly Control[];
}

export function privacyVM(): PrivacyVM {
  return {
    heading: "What the relay can see: timing, sizes, counts",
    version: `Relay privacy statement v${PRIVACY_STATEMENT.version} · effective ${PRIVACY_STATEMENT.effective}`,
    summary: PRIVACY_STATEMENT.summary,
    sections: [
      { title: "What the relay can see", items: PRIVACY_STATEMENT.canSee },
      { title: "What the relay cannot see", items: PRIVACY_STATEMENT.cannotSee },
      { title: "How long it keeps things", items: PRIVACY_STATEMENT.retention },
      { title: "Limits of this guarantee", items: PRIVACY_STATEMENT.limits },
    ],
  };
}

function deviceRow(d: PairedDevice, nowMs: number, online: boolean): DeviceRowVM {
  const seen = d.lastSeenAt === null ? "never seen" : `seen ${formatAge(d.lastSeenAt, nowMs)}`;
  const via = d.transport ? ` · ${ROUTE_LABEL[d.transport]}` : "";
  return {
    key: d.id,
    label: d.isThisDevice ? `${d.label} (this phone)` : d.label,
    detail: d.status === "revoked" ? `revoked · ${d.fingerprintPrefix}` : `${d.fingerprintPrefix} · ${seen}${via}`,
    isThisDevice: d.isThisDevice,
    revoke:
      d.status === "revoked"
        ? null
        : control(`device:${d.id}:revoke`, "button", `Revoke ${d.label}`, {
            destructive: true,
            hint: "Asks you to type the device name to confirm",
            disabledReason: online ? null : "revocation needs a live connection to the workstation",
          }),
  };
}

const KIND_LABEL: Readonly<Record<QueueItem["kind"], string>> = {
  "orc.prompt": "orc prompt",
  "orc.subthread.intervene": "sub-thread reply",
  "decision.respond": "decision",
  "push.token.register": "push registration",
};

function preview(item: QueueItem): string {
  const p = item.payload as { text?: string; response?: { action: string }; decisionId?: string };
  if (typeof p.text === "string") return p.text.length > 80 ? `${p.text.slice(0, 79)}…` : p.text;
  if (p.response && p.decisionId) return `${p.response.action} ${p.decisionId}`;
  return item.kind;
}

export function queueRow(item: QueueItem, notEditableReason: string | null, tz = 0): QueueRowVM {
  const stateCopy =
    item.state === "failed" && item.failure
      ? `Failed: ${item.failure.reason}`
      : item.state === "acked" && item.receiptId
        ? `Applied — receipt ${item.receiptId}`
        : item.state === "sending" && item.lastRoute
          ? `Sending… via ${ROUTE_LABEL[item.lastRoute]}`
          : QUEUE_STATE_COPY[item.state];
  const holdNote =
    item.relayHold?.state === "held" ? `Held by relay until the workstation reconnects (expires ${formatClock(item.relayHold.expiresAt, tz)})` : null;
  return {
    key: item.commandId,
    kindLabel: KIND_LABEL[item.kind],
    preview: preview(item),
    state: item.state,
    stateCopy,
    holdNote,
    edit: control(`queue:${item.commandId}:edit`, "button", `Edit queued ${KIND_LABEL[item.kind]}`, { disabledReason: notEditableReason }),
    remove: control(`queue:${item.commandId}:delete`, "button", `Delete ${KIND_LABEL[item.kind]} from this phone`, {
      destructive: true,
      disabledReason: item.state === "sending" && item.relayHold === null ? "in flight — wait for the receipt" : null,
    }),
    retry: item.state === "failed" && item.failure?.retryable ? control(`queue:${item.commandId}:retry`, "button", `Retry ${KIND_LABEL[item.kind]}`) : null,
  };
}

export interface SettingsInputs {
  readonly cache: MobileCache;
  readonly connection: ConnectionIndicator;
  readonly online: boolean;
  readonly pairing: PairingStage;
  readonly notifications: NotificationPrefs;
  readonly voice: VoicePrefs;
  readonly queue: readonly QueueItem[];
  readonly notEditableReason: (item: QueueItem) => string | null;
  readonly nowMs: number;
  readonly tzOffsetMinutes?: number;
}

export function buildSettingsVM(inputs: SettingsInputs): SettingsVM {
  const devices = inputs.cache.devices.map((d) => deviceRow(d, inputs.nowMs, inputs.online));
  const notificationToggles = NOTIFICATION_CATEGORIES.map((c) =>
    control(`notify:${c}`, "switch", `${CATEGORY_LABEL[c]} notifications`, { checked: inputs.notifications.categories[c] }),
  );
  const q = inputs.notifications.quietHours;
  const quietHours = control("notify:quiet-hours", "switch", q ? `Quiet hours ${String(Math.floor(q.startMinute / 60)).padStart(2, "0")}:${String(q.startMinute % 60).padStart(2, "0")} to ${String(Math.floor(q.endMinute / 60)).padStart(2, "0")}:${String(q.endMinute % 60).padStart(2, "0")}` : "Quiet hours", { checked: q !== null });
  const timeSensitive = control("notify:time-sensitive", "switch", "Let always-escalate decisions break through quiet hours", { checked: inputs.notifications.timeSensitiveEscalations });
  const liveActivities = control("notify:live-activities", "switch", "Live Activities and Live Updates", { checked: inputs.notifications.liveActivities });
  const cloudOptIn = control("voice:cloud-opt-in", "switch", "Allow cloud dictation", { checked: inputs.voice.cloudDictationOptIn, hint: CLOUD_DICTATION_PRIVACY_COPY });
  const queue = inputs.queue.map((item) => queueRow(item, inputs.notEditableReason(item), inputs.tzOffsetMinutes ?? 0));
  const syncNow = control("sync:now", "button", "Sync now", { disabledReason: inputs.online ? null : "offline — showing cached data" });
  const pairing = buildPairingVM(inputs.pairing);
  return {
    connection: inputs.connection,
    syncNow,
    pairing,
    devices,
    notificationToggles,
    quietHours,
    timeSensitive,
    liveActivities,
    voice: { engineLabel: inputs.voice.cloudDictationOptIn ? "Cloud dictation allowed" : "On-device transcription only", cloudOptIn, privacyCopy: CLOUD_DICTATION_PRIVACY_COPY },
    queue,
    privacy: privacyVM(),
    allControls: [
      syncNow,
      ...pairing.controls,
      ...devices.flatMap((d) => (d.revoke ? [d.revoke] : [])),
      ...notificationToggles,
      quietHours,
      timeSensitive,
      liveActivities,
      cloudOptIn,
      ...queue.flatMap((r) => [r.edit, r.remove, ...(r.retry ? [r.retry] : [])]),
    ],
  };
}

// ---------------------------------------------------------------------------
// Revocation (typed confirmation, live-only)
// ---------------------------------------------------------------------------

export type RevokeResult =
  | { readonly kind: "confirmation-mismatch" }
  | { readonly kind: "receipt"; readonly receipt: CommandReceipt; readonly revokedSelf: boolean }
  | { readonly kind: "unreachable"; readonly reason: string };

export async function revokeDevice(commands: CommandClient, device: PairedDevice, typed: string, online: boolean): Promise<RevokeResult> {
  if (typed.trim() !== device.label) return { kind: "confirmation-mismatch" };
  if (!online) return { kind: "unreachable", reason: "revocation needs a live connection to the workstation" };
  const outcome = await commands.send(commands.build("device.revoke", { deviceId: device.id }));
  if (outcome.kind !== "receipt") return { kind: "unreachable", reason: outcome.kind === "unreachable" ? outcome.reason : "held by relay" };
  return { kind: "receipt", receipt: outcome.receipt, revokedSelf: device.isThisDevice };
}
