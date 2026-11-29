/**
 * 3-verbosity screen-reader announcement engine (Story D6-6 AC4–AC6).
 *
 * - Every event family the UI projects has a template at each verbosity
 *   (`announce.<family>.<verbosity>` in the string catalog). An empty quiet
 *   template means "silent at quiet"; the coverage test enumerates
 *   `ANNOUNCE_FAMILIES` so a new family without templates fails CI.
 * - `assertive` is reserved for decision-required and error.
 * - Identical announcements collapse; bursts coalesce to one announcement per
 *   1.5 s with "…and N more events", so streaming never storms the reader.
 */
import { i18n, type MessageKey, type Params } from "../i18n/i18n.svelte";

export type Verbosity = "quiet" | "standard" | "verbose";
export const VERBOSITIES: readonly Verbosity[] = ["quiet", "standard", "verbose"];
export const VERBOSITY_STORAGE_KEY = "tamma.desktop.verbosity.v1";

export const ANNOUNCE_FAMILIES = [
  "workflow",
  "phase",
  "decision",
  "escalation",
  "provider_switch",
  "failover",
  "quota",
  "transport",
  "policy",
  "reversible",
  "error",
] as const;
export type AnnounceFamily = (typeof ANNOUNCE_FAMILIES)[number];

/** Families that interrupt (decision-required + error); all others are polite. */
export const ASSERTIVE_FAMILIES: ReadonlySet<AnnounceFamily> = new Set(["decision", "error"]);

export const RATE_LIMIT_MS = 1500;
export const DEDUPE_WINDOW_MS = 4000;

export function templateKey(family: AnnounceFamily, verbosity: Verbosity): MessageKey {
  return `announce.${family}.${verbosity}` as MessageKey;
}

export interface Announcement {
  text: string;
  politeness: "polite" | "assertive";
  family: AnnounceFamily;
  at: number;
}

export interface AnnouncerClock {
  now(): number;
  setTimeout(fn: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

const realClock: AnnouncerClock = {
  now: () => Date.now(),
  setTimeout: (fn, ms) => setTimeout(fn, ms),
  clearTimeout: (h) => clearTimeout(h as ReturnType<typeof setTimeout>),
};

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

export class Announcer {
  verbosity = $state<Verbosity>("standard");
  /** Current live-region text (rendered by `LiveRegion.svelte`). */
  polite = $state("");
  assertive = $state("");
  /** Everything actually announced (bounded; diagnostics + tests). */
  log = $state<Announcement[]>([]);

  private queue: Announcement[] = [];
  private lastAt = Number.NEGATIVE_INFINITY;
  private recent = new Map<string, number>();
  private timer: unknown = null;

  constructor(
    private readonly clock: AnnouncerClock = realClock,
    private readonly storage: Storage | null = safeStorage(),
  ) {
    let saved: string | null = null;
    try {
      saved = this.storage?.getItem(VERBOSITY_STORAGE_KEY) ?? null;
    } catch {
      saved = null;
    }
    if (VERBOSITIES.includes(saved as Verbosity)) this.verbosity = saved as Verbosity;
  }

  setVerbosity(v: Verbosity): void {
    if (!VERBOSITIES.includes(v)) return;
    this.verbosity = v;
    try {
      this.storage?.setItem(VERBOSITY_STORAGE_KEY, v);
    } catch {
      // In-memory only when storage is unavailable.
    }
  }

  /** Render a family's template at a verbosity ("" = silent at that level). */
  render(family: AnnounceFamily, params: Params = {}, verbosity: Verbosity = this.verbosity): string {
    return i18n.t(templateKey(family, verbosity), params).trim();
  }

  /** Queue one engine-state transition; returns the text that will be read (or ""). */
  announce(family: AnnounceFamily, params: Params = {}): string {
    const text = this.render(family, params);
    if (!text) return "";
    const now = this.clock.now();
    for (const [k, at] of this.recent) if (now - at > DEDUPE_WINDOW_MS) this.recent.delete(k);
    if (this.recent.has(text) || this.queue.some((q) => q.text === text)) return "";
    this.recent.set(text, now);
    this.queue.push({ text, politeness: ASSERTIVE_FAMILIES.has(family) ? "assertive" : "polite", family, at: now });
    this.pump();
    return text;
  }

  private pump(): void {
    if (this.timer !== null || this.queue.length === 0) return;
    const wait = this.lastAt + RATE_LIMIT_MS - this.clock.now();
    if (wait <= 0) {
      this.flush();
      return;
    }
    this.timer = this.clock.setTimeout(() => {
      this.timer = null;
      this.flush();
    }, wait);
  }

  /** Speak the head of the queue; anything else queued coalesces into "…and N more". */
  private flush(): void {
    const head = this.queue.shift();
    if (!head) return;
    const rest = this.queue.splice(0);
    const assertive = head.politeness === "assertive" || rest.some((r) => r.politeness === "assertive");
    const text = rest.length > 0 ? `${head.text} ${i18n.t("announce.more", { count: rest.length })}` : head.text;
    const item: Announcement = { ...head, text, politeness: assertive ? "assertive" : "polite", at: this.clock.now() };
    this.lastAt = item.at;
    if (assertive) this.assertive = text;
    else this.polite = text;
    this.log = [...this.log.slice(-49), item];
  }

  /** Drop pending output (tests, teardown). */
  reset(): void {
    if (this.timer !== null) this.clock.clearTimeout(this.timer);
    this.timer = null;
    this.queue = [];
    this.recent.clear();
    this.lastAt = Number.NEGATIVE_INFINITY;
    this.polite = "";
    this.assertive = "";
    this.log = [];
  }
}

export const announcer = new Announcer();
