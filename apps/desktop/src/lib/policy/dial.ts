/**
 * Autonomy Dial read model (Story D6-2 AC4–AC6, AC8).
 *
 * Tick marks and the effect summary are two renderings of ONE function over
 * the D4 action-catalog thresholds, so the popover can never imply that an
 * always-escalate class is auto-approved when the catalog says otherwise
 * (pinned by the consistency test). Nothing about thresholds is hardcoded
 * here: an empty catalog renders an honest "catalog unavailable" state.
 */
import type { ActionClassThreshold, PolicyChange, Project } from "../ipc/types";
import { AUTONOMY_MAX, AUTONOMY_MIN } from "../ipc/types";

export interface ClassStatus {
  actionClass: string;
  label: string;
  /** Level from which the class is permitted; null = hard floor. */
  at: number | null;
  permitted: boolean;
}

/** Per-class status at a dial value: the single source for ticks + summary. */
export function classesAt(catalog: readonly ActionClassThreshold[], value: number): ClassStatus[] {
  return catalog.map((c) => ({ actionClass: c.actionClass, label: c.label, at: c.at, permitted: c.at !== null && value >= c.at }));
}

export interface Tick {
  at: number;
  /** 0–100 % position along the 0–100 track. */
  pos: number;
  labels: string[];
  /** Canonical v2 action IDs at this threshold. */
  actionClasses: string[];
  reached: boolean;
}

export function ticksFor(catalog: readonly ActionClassThreshold[], value: number): Tick[] {
  const byLevel = new Map<number, { labels: string[]; actionClasses: string[] }>();
  for (const c of classesAt(catalog, value)) {
    if (c.at === null || c.at < AUTONOMY_MIN || c.at > AUTONOMY_MAX) continue;
    const prev = byLevel.get(c.at) ?? { labels: [], actionClasses: [] };
    byLevel.set(c.at, {
      labels: [...prev.labels, c.label],
      actionClasses: [...prev.actionClasses, c.actionClass],
    });
  }
  return [...byLevel.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([at, { labels, actionClasses }]) => ({
      at,
      pos: ((at - AUTONOMY_MIN) / (AUTONOMY_MAX - AUTONOMY_MIN)) * 100,
      labels,
      actionClasses,
      reached: value >= at,
    }));
}

export interface EffectSummary {
  value: number;
  auto: string[];
  escalate: string[];
  floor: string[];
  floorEntries: { actionClass: string; label: string }[];
  /** True when the read model reported no thresholds (render honestly). */
  unavailable: boolean;
}

export function effectSummary(catalog: readonly ActionClassThreshold[], value: number): EffectSummary {
  const all = classesAt(catalog, value);
  const floorItems = all.filter((c) => c.at === null);
  return {
    value,
    auto: all.filter((c) => c.permitted).map((c) => c.label),
    escalate: all.filter((c) => !c.permitted && c.at !== null).map((c) => c.label),
    floor: floorItems.map((c) => c.label),
    floorEntries: floorItems.map((c) => ({ actionClass: c.actionClass, label: c.label })),
    unavailable: catalog.length === 0,
  };
}

/** The next notch above the value: what one more step of autonomy buys. */
export function nextUnlock(catalog: readonly ActionClassThreshold[], value: number): { at: number; labels: string[] } | null {
  const next = ticksFor(catalog, value).find((t) => t.at > value);
  return next ? { at: next.at, labels: next.labels } : null;
}

/**
 * A short list for one line of text: the first `max` labels joined, plus how many more.
 * The full list stays on Settings → Automation → Autonomy.
 */
export function shortList(labels: readonly string[], max = 3): { list: string; more: number } {
  return { list: labels.slice(0, max).join(" · "), more: Math.max(0, labels.length - max) };
}

export function clampDial(v: number): number {
  if (!Number.isFinite(v)) return AUTONOMY_MIN;
  return Math.min(AUTONOMY_MAX, Math.max(AUTONOMY_MIN, Math.round(v)));
}

/** Keyboard step: ±1, Shift ±5, Home/End to the bounds. */
export function stepDial(value: number, key: string, shift: boolean): number | null {
  const step = shift ? 5 : 1;
  switch (key) {
    case "ArrowUp":
    case "ArrowRight":
      return clampDial(value + step);
    case "ArrowDown":
    case "ArrowLeft":
      return clampDial(value - step);
    case "PageUp":
      return clampDial(value + 5);
    case "PageDown":
      return clampDial(value - 5);
    case "Home":
      return AUTONOMY_MIN;
    case "End":
      return AUTONOMY_MAX;
    default:
      return null;
  }
}

/**
 * Workflows mid-run when policy changes: they re-read policy at their next gate
 * (never retroactively re-leashed), so the toast names exactly these.
 */
export function affectedWorkflows(projects: readonly Project[]): string[] {
  return projects.filter((p) => p.status === "running" || p.status === "waiting_decision").map((p) => p.name);
}

export function latestChanges(history: readonly PolicyChange[], limit = 20): PolicyChange[] {
  if (!(limit > 0)) return [];
  return history.slice(-limit).reverse();
}
