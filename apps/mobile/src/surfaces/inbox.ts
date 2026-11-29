/**
 * Inbox surface: revisioned Lawh decision pages and Task View approvals as
 * `DecisionCard`s (UX §3.1, DESIGN-SYSTEM §4.6).
 *
 * - Responses are idempotent commands carrying the card's revision (CAS);
 *   the card renders the daemon's receipt, never an optimistic "sent".
 * - A conflict renders the honest notice ("already decided by desktop at
 *   14:02") — first authorized completion wins.
 * - Always-Escalate floor actions require an explicit acknowledgement before
 *   any verdict, are visually distinct, and are never bulk-actionable.
 * - Offline, a verdict waits in the phone queue as `queued-local` (never
 *   held by the relay) and is re-validated live against the revision.
 */

import { control, type Control } from "../a11y/controls";
import type { CommandClient } from "../commands/client";
import type { CommandReceipt, DecisionResponse } from "../commands/kinds";
import type { DecisionCardData, MobileCache } from "../contracts/model";
import { formatAge, formatClock } from "../core/time";
import type { PromptQueueEngine, QueueItem } from "../queue/engine";
import { QUEUE_STATE_COPY } from "@tamma/saqr-protocol/queue";

export type CardStatus = "pending" | "submitting" | "queued" | "applied" | "resolved-elsewhere" | "failed" | "resolved";

export interface CardLocalState {
  readonly status: CardStatus;
  readonly notice: string | null;
  readonly receiptId: string | null;
}

export interface DecisionCardVM {
  readonly key: string;
  readonly id: string;
  readonly heading: string;
  readonly sourceLabel: string;
  readonly title: string;
  readonly subject: string;
  readonly whyLine: string;
  readonly ageLabel: string;
  readonly chips: readonly string[];
  readonly alwaysEscalate: { readonly classLabel: string; readonly acknowledged: boolean } | null;
  readonly status: CardStatus;
  readonly notice: { readonly role: "alert" | "status"; readonly text: string } | null;
  readonly bulkSelectable: boolean;
  readonly accessibilityLabel: string;
  readonly controls: {
    readonly approve: Control | null;
    readonly reject: Control | null;
    readonly votes: readonly Control[];
    readonly escalate: Control;
    readonly acknowledge: Control | null;
    readonly diff: Control | null;
  };
}

export interface InboxVM {
  readonly title: string;
  readonly pendingCount: number;
  readonly cards: readonly DecisionCardVM[];
  readonly emptyState: string | null;
  readonly bulkApprove: Control | null;
  readonly allControls: readonly Control[];
}

export interface InboxInputs {
  readonly cache: MobileCache;
  readonly local: ReadonlyMap<string, CardLocalState>;
  readonly acknowledged: ReadonlySet<string>;
  readonly queue: readonly QueueItem[];
  readonly nowMs: number;
  readonly tzOffsetMinutes?: number;
}

const SOURCE_LABEL = { lawh: "Lawh decision", "task-view": "Task View approval" } as const;

function queuedFor(queue: readonly QueueItem[], decisionId: string): QueueItem | undefined {
  return [...queue].reverse().find((q) => q.kind === "decision.respond" && q.targetKey === `decision:${decisionId}`);
}

export function conflictNotice(by: string, at: number, tz = 0): string {
  return `already decided by ${by} at ${formatClock(at, tz)}`;
}

function cardVM(d: DecisionCardData, inputs: InboxInputs): DecisionCardVM {
  const tz = inputs.tzOffsetMinutes ?? 0;
  const local = inputs.local.get(d.id);
  const queued = queuedFor(inputs.queue, d.id);
  let status: CardStatus = local?.status ?? "pending";
  let notice: DecisionCardVM["notice"] = local?.notice ? { role: status === "resolved-elsewhere" || status === "failed" ? "alert" : "status", text: local.notice } : null;

  if (queued && (status === "pending" || status === "queued")) {
    if (queued.state === "failed" && queued.failure) {
      status = queued.failure.code === "conflict" ? "resolved-elsewhere" : "failed";
      notice = {
        role: "alert",
        text: queued.failure.conflict ? conflictNotice(queued.failure.conflict.by, queued.failure.conflict.at, tz) : `Failed: ${queued.failure.reason}`,
      };
    } else if (queued.state === "acked") {
      status = "applied";
      notice = { role: "status", text: `Applied — receipt ${queued.receiptId ?? ""}`.trim() };
    } else if (queued.state !== "superseded") {
      status = "queued";
      notice = { role: "status", text: QUEUE_STATE_COPY[queued.state] };
    }
  }
  if (d.status === "resolved" && status === "pending") {
    status = "resolved";
    notice = d.resolution ? { role: "status", text: conflictNotice(d.resolution.by, d.resolution.at, tz) } : null;
  }

  const actionable = status === "pending";
  const ackNeeded = d.alwaysEscalate !== null && !inputs.acknowledged.has(d.id);
  const blockReason = !actionable
    ? status === "submitting"
      ? "waiting for the workstation's receipt"
      : status === "queued"
        ? "a response is already queued on this phone"
        : "this decision is no longer pending"
    : ackNeeded
      ? `acknowledge the ${d.alwaysEscalate?.actionClass} floor action first`
      : null;

  const isVote = d.source === "lawh" && d.options.length > 0;
  const chips = [
    ...(d.severity.blocking > 0 ? [`${d.severity.blocking} blocking`] : []),
    ...(d.severity.advisory > 0 ? [`${d.severity.advisory} advisory`] : []),
    `rev ${d.revision}`,
  ];

  return {
    key: d.id,
    id: d.id,
    heading: d.alwaysEscalate ? "⚠ ALWAYS-ESCALATE — DECISION REQUIRED" : "⚑ DECISION REQUIRED",
    sourceLabel: SOURCE_LABEL[d.source],
    title: d.title,
    subject: d.subject,
    whyLine: d.whyLine,
    ageLabel: `${formatAge(d.createdAt, inputs.nowMs)} · dial ${d.dialAtEscalation}`,
    chips,
    alwaysEscalate: d.alwaysEscalate ? { classLabel: d.alwaysEscalate.actionClass, acknowledged: !ackNeeded } : null,
    status,
    notice,
    // Bulk approve covers routine approve/reject cards only: never always-escalate, never Lawh votes.
    bulkSelectable: d.alwaysEscalate === null && !isVote && actionable,
    accessibilityLabel: `${d.alwaysEscalate ? "Always-escalate decision" : "Decision"}: ${d.title}. ${d.subject}. ${d.whyLine}. ${chips.join(", ")}.`,
    controls: {
      approve: isVote ? null : control(`${d.id}:approve`, "button", `Approve ${d.title}`, { disabledReason: blockReason }),
      reject: isVote ? null : control(`${d.id}:reject`, "button", `Reject ${d.title}`, { disabledReason: blockReason, destructive: true }),
      votes: isVote ? d.options.map((o) => control(`${d.id}:vote:${o.id}`, "radio", `Vote "${o.label}" on ${d.title}`, { disabledReason: blockReason, selected: false })) : [],
      escalate: control(`${d.id}:escalate`, "button", `Escalate ${d.title} to me later`, {
        disabledReason: actionable ? null : blockReason,
      }),
      acknowledge: d.alwaysEscalate
        ? control(`${d.id}:ack`, "checkbox", `I understand ${d.alwaysEscalate.actionClass} is an always-escalate action`, {
            checked: !ackNeeded,
            disabledReason: actionable ? null : blockReason,
          })
        : null,
      diff: d.diffRef ? control(`${d.id}:diff`, "link", `View diff for ${d.title}`) : null,
    },
  };
}

export function buildInboxVM(inputs: InboxInputs): InboxVM {
  const decisions = [...inputs.cache.decisions]
    .filter((d) => d.status === "pending" || inputs.local.has(d.id) || queuedFor(inputs.queue, d.id))
    .sort((a, b) => Number(b.alwaysEscalate !== null) - Number(a.alwaysEscalate !== null) || a.createdAt - b.createdAt);
  const cards = decisions.map((d) => cardVM(d, inputs));
  const pendingCount = cards.filter((c) => c.status === "pending").length;
  const running = inputs.cache.workflows.filter((w) => w.state === "running").length;
  const bulkable = cards.filter((c) => c.bulkSelectable);
  const bulkApprove =
    bulkable.length > 1
      ? control("inbox:bulk-approve", "button", `Approve ${bulkable.length} routine decisions`, {
          hint: "Always-escalate decisions are excluded and must be decided one by one",
        })
      : null;
  const allControls = cards.flatMap((c) => [
    ...(c.controls.approve ? [c.controls.approve] : []),
    ...(c.controls.reject ? [c.controls.reject] : []),
    ...c.controls.votes,
    c.controls.escalate,
    ...(c.controls.acknowledge ? [c.controls.acknowledge] : []),
    ...(c.controls.diff ? [c.controls.diff] : []),
  ]);
  return {
    title: "Inbox",
    pendingCount,
    cards,
    emptyState: cards.length === 0 ? `Nothing needs you — ${running} workflow${running === 1 ? "" : "s"} running` : null,
    bulkApprove,
    allControls: bulkApprove ? [bulkApprove, ...allControls] : allControls,
  };
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

export type RespondResult =
  | { readonly kind: "ack-required"; readonly actionClass: string }
  | { readonly kind: "not-pending" }
  | { readonly kind: "invalid-option" }
  | { readonly kind: "queued"; readonly commandId: string }
  | { readonly kind: "receipt"; readonly receipt: CommandReceipt }
  | { readonly kind: "unreachable"; readonly reason: string };

export interface InboxControllerDeps {
  readonly cache: () => MobileCache;
  readonly commands: CommandClient;
  readonly queue: PromptQueueEngine;
  readonly isOnline: () => boolean;
  readonly onLocalState: (decisionId: string, state: CardLocalState) => void;
  readonly tzOffsetMinutes?: number;
}

export class InboxController {
  readonly #deps: InboxControllerDeps;
  readonly #acknowledged = new Set<string>();

  constructor(deps: InboxControllerDeps) {
    this.#deps = deps;
  }

  get acknowledged(): ReadonlySet<string> {
    return this.#acknowledged;
  }

  acknowledge(decisionId: string): void {
    this.#acknowledged.add(decisionId);
  }

  async respond(decisionId: string, response: DecisionResponse): Promise<RespondResult> {
    const d = this.#deps.cache().decisions.find((x) => x.id === decisionId);
    if (!d || d.status !== "pending") return { kind: "not-pending" };
    if (d.alwaysEscalate && !this.#acknowledged.has(d.id)) return { kind: "ack-required", actionClass: d.alwaysEscalate.actionClass };
    if (response.action === "vote" && !d.options.some((o) => o.id === response.optionId)) return { kind: "invalid-option" };
    const payload = { decisionId: d.id, response, acknowledgedAlwaysEscalate: d.alwaysEscalate !== null };

    if (!this.#deps.isOnline()) {
      const item = await this.#deps.queue.enqueue({ kind: "decision.respond", payload, targetKey: `decision:${d.id}`, expectedRevision: d.revision });
      this.#deps.onLocalState(d.id, { status: "queued", notice: QUEUE_STATE_COPY["queued-local"], receiptId: null });
      return { kind: "queued", commandId: item.commandId };
    }

    const envelope = this.#deps.commands.build("decision.respond", payload, { expectedRevision: d.revision });
    this.#deps.onLocalState(d.id, { status: "submitting", notice: null, receiptId: null });
    const outcome = await this.#deps.commands.send(envelope);
    if (outcome.kind !== "receipt") {
      const reason = outcome.kind === "unreachable" ? outcome.reason : "held by relay";
      this.#deps.onLocalState(d.id, { status: "pending", notice: `Not sent — workstation unreachable (${reason})`, receiptId: null });
      return { kind: "unreachable", reason };
    }
    const r = outcome.receipt;
    const tz = this.#deps.tzOffsetMinutes ?? 0;
    switch (r.status) {
      case "applied":
        this.#deps.onLocalState(d.id, { status: "applied", notice: `Applied — receipt ${r.receiptId}`, receiptId: r.receiptId });
        break;
      case "accepted":
        // Delivered, not yet executed: keep waiting for the applied receipt (no optimistic "done").
        this.#deps.onLocalState(d.id, { status: "submitting", notice: QUEUE_STATE_COPY.delivered, receiptId: r.receiptId });
        break;
      case "conflict":
        this.#deps.onLocalState(d.id, {
          status: "resolved-elsewhere",
          notice: r.resolvedBy ? conflictNotice(r.resolvedBy.surface, r.resolvedBy.at, tz) : r.reason,
          receiptId: r.receiptId,
        });
        break;
      case "rejected":
        this.#deps.onLocalState(d.id, { status: "failed", notice: `Failed: ${r.reason}`, receiptId: r.receiptId });
        break;
    }
    return { kind: "receipt", receipt: r };
  }

  /** Bulk approve routine cards only; always-escalate cards are skipped with a reason. */
  async bulkApprove(ids: readonly string[]): Promise<{ readonly results: ReadonlyMap<string, RespondResult>; readonly skipped: readonly { id: string; reason: string }[] }> {
    const results = new Map<string, RespondResult>();
    const skipped: { id: string; reason: string }[] = [];
    for (const id of ids) {
      const d = this.#deps.cache().decisions.find((x) => x.id === id);
      if (d?.alwaysEscalate) {
        skipped.push({ id, reason: "always-escalate — decide individually" });
        continue;
      }
      if (d && d.options.length > 0) {
        skipped.push({ id, reason: "a Lawh vote needs an explicit choice" });
        continue;
      }
      results.set(id, await this.respond(id, { action: "approve" }));
    }
    return { results, skipped };
  }
}
