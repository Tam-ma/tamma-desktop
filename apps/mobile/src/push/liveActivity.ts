/**
 * Live Activity / Android Live Update state projector (UX §4, D7-5 D5).
 *
 * Projects the synced cache into start/update/end operations for the three
 * activity types; the native bridge (ActivityKit / Live Updates) only renders
 * them. Updates fire on state-class changes (phase transition, decision
 * arrival/resolution, failover) with a 30 s minimum gap per activity — the
 * client twin of the relay's wake cooldown — so a burst of events is one
 * update. Ending is never delayed: a decision resolved anywhere ends the
 * activity on the next projection.
 */

import type { MobileCache } from "../contracts/model";
import { links } from "../navigation/routes";

export type LiveActivityKind = "workflow-progress" | "decision-pending" | "quota-failover";

export interface LiveActivityContent {
  readonly activityId: string;
  readonly kind: LiveActivityKind;
  readonly title: string;
  readonly detail: string;
  readonly progressPercent: number | null;
  readonly deepLink: string;
  readonly actions: readonly ("accept" | "revise" | "open" | "inspect")[];
  /** Changes in this key are "state-class" changes. */
  readonly stateClass: string;
}

export type LiveActivityOp =
  | { readonly op: "start"; readonly content: LiveActivityContent }
  | { readonly op: "update"; readonly content: LiveActivityContent }
  | { readonly op: "end"; readonly activityId: string };

export interface LiveActivityBridge {
  apply(ops: readonly LiveActivityOp[]): Promise<void>;
}

interface Tracked {
  readonly content: LiveActivityContent;
  readonly lastUpdateAt: number;
}

export const LIVE_ACTIVITY_MIN_GAP_MS = 30_000;

function desired(cache: MobileCache): LiveActivityContent[] {
  const out: LiveActivityContent[] = [];
  const accountName = (id: string) => cache.accounts.find((a) => a.id === id)?.displayName ?? id;
  for (const w of cache.workflows) {
    if (w.state !== "running" && w.state !== "waiting-input") continue;
    out.push({
      activityId: `wf:${w.id}`,
      kind: "workflow-progress",
      title: w.title,
      detail: `${w.phase}${w.progressPercent !== null ? ` ▸ ${w.progressPercent}%` : ""} · ${w.providerChain.at(-1) ?? "—"}`,
      progressPercent: w.progressPercent,
      deepLink: links.workflow(w.id),
      actions: ["open"],
      stateClass: `${w.state}:${w.phase}`,
    });
  }
  const pending = cache.decisions.filter((d) => d.status === "pending").sort((a, b) => a.createdAt - b.createdAt);
  const top = pending[0];
  if (top) {
    out.push({
      activityId: "decisions",
      kind: "decision-pending",
      title: pending.length === 1 ? `⚑ ${top.title} needs you` : `⚑ ${pending.length} decisions`,
      detail: `${top.subject}${top.severity.blocking > 0 ? ` — ${top.severity.blocking} blocking` : ""}`,
      progressPercent: null,
      deepLink: links.decision(top.id),
      // Lock-screen Accept is only offered when it is safe to one-tap: never for always-escalate floor actions.
      actions: top.alwaysEscalate ? ["open"] : ["accept", "revise"],
      stateClass: pending.map((d) => `${d.id}@${d.revision}`).join(","),
    });
  }
  for (const f of cache.failovers) {
    if (f.status !== "active") continue;
    out.push({
      activityId: `failover:${f.id}`,
      kind: "quota-failover",
      title: `⇄ ${accountName(f.fromAccountId)} exhausted → ${accountName(f.toAccountId)}`,
      detail: f.handoffId ? `handoff ${f.handoffId}` : "handing off",
      progressPercent: null,
      deepLink: links.failover(f.id),
      actions: ["inspect"],
      stateClass: f.status,
    });
  }
  return out;
}

const sameContent = (a: LiveActivityContent, b: LiveActivityContent) =>
  a.title === b.title && a.detail === b.detail && a.progressPercent === b.progressPercent && a.stateClass === b.stateClass;

export class LiveActivityProjector {
  readonly #minGapMs: number;
  readonly #tracked = new Map<string, Tracked>();

  constructor(minGapMs = LIVE_ACTIVITY_MIN_GAP_MS) {
    this.#minGapMs = minGapMs;
  }

  project(cache: MobileCache, nowMs: number, enabled: boolean): LiveActivityOp[] {
    const ops: LiveActivityOp[] = [];
    const want = enabled ? desired(cache) : [];
    const wantIds = new Set(want.map((c) => c.activityId));

    for (const id of [...this.#tracked.keys()]) {
      if (!wantIds.has(id)) {
        this.#tracked.delete(id);
        ops.push({ op: "end", activityId: id });
      }
    }
    for (const content of want) {
      const tracked = this.#tracked.get(content.activityId);
      if (!tracked) {
        this.#tracked.set(content.activityId, { content, lastUpdateAt: nowMs });
        ops.push({ op: "start", content });
        continue;
      }
      if (sameContent(tracked.content, content)) continue;
      if (nowMs - tracked.lastUpdateAt < this.#minGapMs) continue; // coalesce: the next projection after the gap carries the latest state
      this.#tracked.set(content.activityId, { content, lastUpdateAt: nowMs });
      ops.push({ op: "update", content });
    }
    return ops;
  }
}
