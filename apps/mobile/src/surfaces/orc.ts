/**
 * Direct `orc` threads: the phone's primary conversation is with the resident
 * orchestrator of each project (MOBILE-REMOTE §6 owner decision — no raw PTY).
 *
 * - Messages render from the synced thread; prompts the phone has not yet seen
 *   applied render from the offline queue with their honest delivery state.
 * - Silent sub-threads collapse into one summary line; any that need a human
 *   surface as intervention cards.
 * - The Autonomy Dial (70–100) edits policy through the audited
 *   `policy.dial.set` command; the displayed value is the daemon's, a pending
 *   edit is shown separately (never optimistic), and edits need a live link.
 */

import { control, type Control } from "../a11y/controls";
import type { CommandClient } from "../commands/client";
import type { CommandReceipt } from "../commands/kinds";
import { AUTONOMY_DIAL } from "../contracts/governance";
import type { AutonomyPolicyView, MobileCache, OrcThread, SubThread } from "../contracts/model";
import { formatClock } from "../core/time";
import type { PromptQueueEngine, QueueItem } from "../queue/engine";
import { QUEUE_STATE_COPY, TERMINAL_QUEUE_STATES } from "@tamma/saqr-protocol/queue";

export interface ThreadListItemVM {
  readonly key: string;
  readonly title: string;
  readonly preview: string;
  readonly interventionCount: number;
  readonly open: Control;
}

export interface MessageVM {
  readonly key: string;
  readonly role: "user" | "orc";
  readonly text: string;
  readonly timeLabel: string;
  /** For phone prompts not yet applied: the six-state delivery copy. */
  readonly delivery: string | null;
}

export interface SubThreadCardVM {
  readonly key: string;
  readonly title: string;
  readonly statusLabel: string;
  readonly summary: string;
  readonly question: string | null;
  readonly intervene: Control | null;
}

export interface AutonomyDialVM {
  readonly value: number;
  readonly pendingValue: number | null;
  readonly min: number;
  readonly max: number;
  readonly ticks: readonly { readonly key: string; readonly label: string; readonly at: number | null; readonly alwaysHuman: boolean }[];
  readonly effectLine: string;
  readonly slider: Control;
  readonly decrement: Control;
  readonly increment: Control;
}

export interface OrcThreadVM {
  readonly title: string;
  readonly messages: readonly MessageVM[];
  readonly subThreads: {
    readonly summaryLine: string;
    readonly expanded: boolean;
    readonly toggle: Control;
    readonly cards: readonly SubThreadCardVM[];
  };
  readonly composer: {
    readonly placeholder: string;
    readonly mode: "queue" | "steer";
    readonly queueMode: Control;
    readonly steerMode: Control;
    readonly send: Control;
    readonly voice: Control;
  };
  readonly queueChip: string | null;
  readonly dial: AutonomyDialVM;
  readonly allControls: readonly Control[];
}

export function buildThreadListVM(cache: MobileCache): readonly ThreadListItemVM[] {
  return cache.threads.map((t) => {
    const interventions = t.subThreads.filter((s) => s.status === "needs-intervention").length;
    const last = t.messages.at(-1);
    return {
      key: t.id,
      title: `orc · ${t.projectName}`,
      preview: last ? `${last.role === "orc" ? "orc: " : "you: "}${last.text}` : "No messages yet",
      interventionCount: interventions,
      open: control(`thread:${t.id}:open`, "button", `Open orc thread for ${t.projectName}${interventions > 0 ? `, ${interventions} need you` : ""}`),
    };
  });
}

export function dialEffectLine(value: number, policy: AutonomyPolicyView): string {
  const escalating = policy.ticks.filter((t) => t.allowedFrom > value).map((t) => t.label);
  const automated = policy.ticks.filter((t) => t.allowedFrom <= value).map((t) => t.label);
  const parts = [`autonomy ${value}`];
  if (escalating.length > 0) parts.push(`${escalating.join(", ")} escalate`);
  if (automated.length > 0) parts.push(`${automated.join(", ")} automated`);
  return parts.join(" — ");
}

export function buildDialVM(policy: AutonomyPolicyView, pendingValue: number | null, online: boolean): AutonomyDialVM {
  const value = policy.value;
  const offline = online ? null : "policy edits need a live connection";
  const busy = pendingValue !== null ? "waiting for the workstation to confirm the last edit" : null;
  const reason = offline ?? busy;
  const effectLine = dialEffectLine(value, policy);
  return {
    value,
    pendingValue,
    min: AUTONOMY_DIAL.min,
    max: AUTONOMY_DIAL.max,
    ticks: policy.ticks.map((t) => ({
      key: t.actionClass,
      label: t.label,
      at: t.allowedFrom > AUTONOMY_DIAL.max ? null : t.allowedFrom,
      alwaysHuman: t.allowedFrom > AUTONOMY_DIAL.max,
    })),
    effectLine,
    slider: control("dial:slider", "adjustable", "Autonomy dial", {
      value: { min: AUTONOMY_DIAL.min, max: AUTONOMY_DIAL.max, now: value, text: effectLine },
      disabledReason: reason,
    }),
    decrement: control("dial:decrement", "button", "Lower autonomy by 1", { disabledReason: reason ?? (value <= AUTONOMY_DIAL.min ? "already at the minimum" : null) }),
    increment: control("dial:increment", "button", "Raise autonomy by 1", { disabledReason: reason ?? (value >= AUTONOMY_DIAL.max ? "already at the maximum" : null) }),
  };
}

function subThreadCard(t: OrcThread, s: SubThread): SubThreadCardVM {
  return {
    key: s.id,
    title: s.title,
    statusLabel: s.status === "needs-intervention" ? "needs you" : s.status === "silent" ? "running silently" : "settled",
    summary: s.summary,
    question: s.question,
    intervene:
      s.status === "needs-intervention"
        ? control(`sub:${s.id}:intervene`, "button", `Reply to orc sub-thread ${s.title}`)
        : s.status === "silent"
          ? control(`sub:${s.id}:intervene`, "button", `Intervene in silent sub-thread ${s.title}`, { hint: `Sends a steering note to orc in ${t.projectName}` })
          : null,
  };
}

export interface OrcThreadInputs {
  readonly thread: OrcThread;
  readonly policy: AutonomyPolicyView;
  readonly queue: readonly QueueItem[];
  readonly expanded: boolean;
  readonly mode: "queue" | "steer";
  readonly draft: string;
  readonly pendingDial: number | null;
  readonly online: boolean;
  /** Why voice is unavailable (e.g. the on-device speech module is not linked), or `null`. */
  readonly voiceUnavailableReason?: string | null;
  readonly tzOffsetMinutes?: number;
}

export function buildOrcThreadVM(inputs: OrcThreadInputs): OrcThreadVM {
  const { thread, queue } = inputs;
  const tz = inputs.tzOffsetMinutes ?? 0;
  const applied = new Set(thread.messages.map((m) => m.commandId).filter((id): id is string => id !== null));
  const messages: MessageVM[] = thread.messages.map((m) => ({
    key: m.id,
    role: m.role,
    text: m.text,
    timeLabel: formatClock(m.at, tz),
    delivery: null,
  }));
  const local = queue.filter((q) => q.kind === "orc.prompt" && q.targetKey === `thread:${thread.id}` && !applied.has(q.commandId) && q.state !== "superseded");
  for (const q of local) {
    const payload = q.payload as { text: string };
    messages.push({
      key: q.commandId,
      role: "user",
      text: payload.text,
      timeLabel: formatClock(q.createdAt, tz),
      delivery: q.state === "failed" && q.failure ? `Failed: ${q.failure.reason}` : QUEUE_STATE_COPY[q.state],
    });
  }

  const silent = thread.subThreads.filter((s) => s.status === "silent").length;
  const needs = thread.subThreads.filter((s) => s.status === "needs-intervention").length;
  const summaryLine =
    thread.subThreads.length === 0
      ? "No sub-threads"
      : `${silent} silent sub-thread${silent === 1 ? "" : "s"}${needs > 0 ? ` · ${needs} need${needs === 1 ? "s" : ""} you` : ""}`;
  // Interventions are never hidden behind the collapse.
  const visible = inputs.expanded ? thread.subThreads : thread.subThreads.filter((s) => s.status === "needs-intervention");
  const cards = visible.map((s) => subThreadCard(thread, s));

  const pendingCount = queue.filter((q) => q.targetKey === `thread:${thread.id}` && !TERMINAL_QUEUE_STATES.has(q.state)).length;
  const queueChip = pendingCount > 0 ? `${pendingCount} queued prompt${pendingCount === 1 ? "" : "s"} ▸ review` : null;
  const empty = inputs.draft.trim().length === 0 ? "type or hold the mic to dictate a prompt" : null;
  const steerUnavailable = thread.activeTurnId === null ? "orc has no active turn to steer" : null;

  const composer = {
    placeholder: `Message orc in ${thread.projectName}`,
    mode: inputs.mode,
    queueMode: control("composer:mode:queue", "radio", "Queue after the current turn", { selected: inputs.mode === "queue" }),
    steerMode: control("composer:mode:steer", "radio", "Steer the current turn", { selected: inputs.mode === "steer", disabledReason: steerUnavailable }),
    send: control("composer:send", "button", inputs.online ? "Send prompt to orc" : "Queue prompt on this phone", { disabledReason: empty }),
    voice: control("composer:voice", "button", "Hold to talk", {
      hint: "Release to transcribe on this device; you review before sending",
      disabledReason: inputs.voiceUnavailableReason ?? null,
    }),
  };
  const dial = buildDialVM(inputs.policy, inputs.pendingDial, inputs.online);
  const toggle = control("subthreads:toggle", "button", inputs.expanded ? "Collapse sub-threads" : `Expand sub-threads: ${summaryLine}`, { selected: inputs.expanded });

  return {
    title: `orc · ${thread.projectName}`,
    messages,
    subThreads: { summaryLine, expanded: inputs.expanded, toggle, cards },
    composer,
    queueChip,
    dial,
    allControls: [
      toggle,
      ...cards.flatMap((c) => (c.intervene ? [c.intervene] : [])),
      composer.queueMode,
      composer.steerMode,
      composer.send,
      composer.voice,
      dial.slider,
      dial.decrement,
      dial.increment,
    ],
  };
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

export interface OrcControllerDeps {
  readonly commands: CommandClient;
  readonly queue: PromptQueueEngine;
  readonly drain: () => Promise<unknown>;
}

export type DialResult =
  | { readonly kind: "receipt"; readonly receipt: CommandReceipt }
  | { readonly kind: "unreachable"; readonly reason: string }
  | { readonly kind: "out-of-range" };

export class OrcController {
  readonly #deps: OrcControllerDeps;

  constructor(deps: OrcControllerDeps) {
    this.#deps = deps;
  }

  /**
   * Every prompt goes through the durable queue first (so a crash or a dead
   * route never loses it), then a drain attempts delivery immediately.
   */
  async sendPrompt(input: { threadId: string; text: string; mode: "queue" | "steer"; source: "keyboard" | "voice" | "share" }): Promise<QueueItem> {
    const text = input.text.trim();
    if (text.length === 0) throw new Error("empty prompt");
    const item = await this.#deps.queue.enqueue({
      kind: "orc.prompt",
      payload: { threadId: input.threadId, text, mode: input.mode, source: input.source },
      targetKey: `thread:${input.threadId}`,
    });
    await this.#deps.drain();
    return this.#deps.queue.get(item.commandId) ?? item;
  }

  async intervene(threadId: string, subThreadId: string, text: string): Promise<QueueItem> {
    const item = await this.#deps.queue.enqueue({
      kind: "orc.subthread.intervene",
      payload: { threadId, subThreadId, text: text.trim() },
      targetKey: `subthread:${subThreadId}`,
    });
    await this.#deps.drain();
    return this.#deps.queue.get(item.commandId) ?? item;
  }

  /** Live-only, audited policy edit (`POLICY.CHANGED` on the daemon). */
  async setDial(value: number): Promise<DialResult> {
    if (!Number.isInteger(value) || value < AUTONOMY_DIAL.min || value > AUTONOMY_DIAL.max) return { kind: "out-of-range" };
    const outcome = await this.#deps.commands.send(this.#deps.commands.build("policy.dial.set", { value }));
    if (outcome.kind === "receipt") return { kind: "receipt", receipt: outcome.receipt };
    return { kind: "unreachable", reason: outcome.kind === "unreachable" ? outcome.reason : "held by relay" };
  }
}
