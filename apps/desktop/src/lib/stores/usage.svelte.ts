/**
 * Usage & Limits store: one cached `provider.quota.snapshot` +
 * `provider.budget.status` reading shared by the Usage & Limits view, the
 * top-bar provider chip popover and the inline `/usage-limits` card (which
 * never refreshes anything itself). Automatic checks are throttled to one per
 * five minutes, including after a failure; Refresh always re-checks.
 *
 * Per-model price overrides and Map to live here too (per-viewer; tammad's
 * price book stays canonical for its own ledger).
 */
import type { ProviderAccount } from "../ipc/types";
import { normalizeBudget, normalizeQuotaSnapshot, poolLimits, type LedgerBuckets, type LimitAccount, type ProviderPool } from "../usage/limits";
import { loadOverrides, normalizeOutside, RANGE_MS, sanitizeOverrides, saveOverrides, type PriceOverride, type UsageRecord } from "../usage/model";
import { normalizeTotals, type TotalsQuery, type TotalsResult } from "../usage/turn-costs";
import { daemon, type DaemonStore } from "./daemon.svelte";

const MAX_ACTIVE_PROBES = 3;
/** Per-viewer choice: include Antigravity use from outside Tamma (read on this computer). */
export const OUTSIDE_ANTIGRAVITY_KEY = "tamma.desktop.usage.antigravityOutside.v1";

/**
 * Off; reading; still reading (the first answer left files for later); read; read in part (still
 * not every file after the last round); or could not be read here (e.g. outside the desktop app).
 */
export type OutsideState = "off" | "reading" | "continuing" | "ready" | "partial" | "unavailable";
/** Asks for Antigravity use outside Tamma at most this many times per load. */
export const OUTSIDE_ROUNDS = 4;
export const AUTO_CHECK_MS = 5 * 60_000;

/** What Try again found: back, still out, asked too soon (once a minute), or could not ask. */
export type TryAgainResult = "back" | "still_out" | "too_soon" | "failed" | "resumed_work" | "next_task";

/** Projected account (event-sourced meters) → limit account, when no snapshot is available. */
export function fromProjected(a: ProviderAccount): LimitAccount {
  const provider = a.provider.toLowerCase();
  const win = (id: string, kind: "session" | "weekly", label: string, m: ProviderAccount["live"]) => ({
    id,
    kind,
    label,
    usedPct: m.pct,
    resetsAt: m.resetsAt,
    modelScope: null,
    badge: id === "live" ? "live" : "passive",
  });
  return {
    id: a.id,
    provider,
    label: a.account,
    plan: a.plan,
    authProfile: "—",
    environment: "local",
    status: a.status,
    windows: [win("live", "session", "5-hour session", a.live), win("passive", "weekly", "7-day weekly", a.passive)],
    credits: [],
    stale: false,
    unavailable: a.live.pct === null && a.passive.pct === null,
    checkedAt: a.live.observedAt,
    limit: a.limit ?? null,
  };
}

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

export class UsageStore {
  snapshot = $state<LimitAccount[] | null>(null);
  ledger = $state<LedgerBuckets | null>(null);
  loading = $state(false);
  error = $state<string | null>(null);
  checkedAt = $state<number | null>(null);
  overrides = $state<Record<string, PriceOverride>>({});
  /** Try again in progress, and its last answer, per account. */
  trying = $state<Record<string, boolean>>({});
  tried = $state<Record<string, TryAgainResult>>({});
  /** Antigravity use outside Tamma: only read after the person turns it on. */
  includeOutside = $state(false);
  outside = $state<UsageRecord[]>([]);
  outsideState = $state<OutsideState>("off");
  /** More calls were found than the host sends: only the newest are shown. */
  outsideTrimmed = $state(false);
  private outsideSequence = 0;
  /** The load in progress, which a second `loadOutside()` joins instead of reading again. */
  private outsideLoad: Promise<void> | null = null;

  /** Snapshot accounts, or the projected accounts until the first reading lands. */
  accounts: LimitAccount[] = $derived.by(() => this.snapshot ?? this.daemon.state.accounts.map(fromProjected));
  pools: ProviderPool[] = $derived.by(() => poolLimits(this.accounts));

  private generation = 0;
  private sequence = 0;
  private snapshotSequence = 0;
  private applied = new Map<string, number>();
  private activeProbes = 0;
  private waiters: Array<() => void> = [];
  private reading: Promise<void> | null = null;
  private inFlight = new Map<string, Promise<void>>();
  checking = $state<Record<string, boolean>>({});
  failures = $state<Record<string, number>>({});
  private lastAttempt = 0;
  private readonly daemon: DaemonStore;
  private readonly storage: Storage | null;
  private readonly now: () => number;

  constructor(daemon: DaemonStore, storage: Storage | null = safeStorage(), now: () => number = Date.now) {
    this.daemon = daemon;
    this.storage = storage;
    this.now = now;
    this.overrides = loadOverrides(storage);
    try {
      this.includeOutside = storage?.getItem(OUTSIDE_ANTIGRAVITY_KEY) === "1";
    } catch {
      this.includeOutside = false;
    }
  }

  /** Turn Antigravity use outside Tamma on (and read it) or off (and forget it). */
  async setIncludeOutside(on: boolean): Promise<void> {
    this.includeOutside = on;
    try {
      if (on) this.storage?.setItem(OUTSIDE_ANTIGRAVITY_KEY, "1");
      else this.storage?.removeItem(OUTSIDE_ANTIGRAVITY_KEY);
    } catch {
      // Remembered for this session only.
    }
    if (on) return this.loadOutside();
    this.cancelOutside();
    this.outside = [];
    this.outsideTrimmed = false;
    this.outsideState = "off";
  }

  /**
   * Stops the rounds of the load in progress (e.g. when Usage & Limits closes). A host read
   * already asked for still finishes there, but its answer is not used and nothing more is asked.
   */
  cancelOutside(): void {
    this.outsideSequence++;
    this.outsideLoad = null;
  }

  /**
   * Reads Antigravity use outside Tamma for the longest range, when it is turned on. An answer
   * that left files for later is shown and asked again (the host keeps what it already read),
   * up to `OUTSIDE_ROUNDS` times; after that the part read so far stays, with a note. While a
   * load is in progress, calling this again joins it rather than starting a second read.
   */
  loadOutside(): Promise<void> {
    if (!this.includeOutside) return Promise.resolve();
    if (this.outsideLoad) return this.outsideLoad;
    const sequence = ++this.outsideSequence;
    const load = this.readOutside(sequence).finally(() => {
      if (this.outsideLoad === load) this.outsideLoad = null;
    });
    this.outsideLoad = load;
    return load;
  }

  private async readOutside(sequence: number): Promise<void> {
    this.outsideState = "reading";
    try {
      for (let round = 1; ; round++) {
        const raw = await this.daemon.request("antigravity_usage_outside", { sinceMs: this.now() - RANGE_MS["90d"] });
        if (sequence !== this.outsideSequence) return;
        const { rows, complete, trimmed } = normalizeOutside(raw);
        this.outside = rows;
        this.outsideTrimmed = trimmed;
        if (complete || round >= OUTSIDE_ROUNDS) {
          this.outsideState = complete ? "ready" : "partial";
          return;
        }
        this.outsideState = "continuing";
      }
    } catch {
      if (sequence !== this.outsideSequence) return;
      this.outside = [];
      this.outsideTrimmed = false;
      this.outsideState = "unavailable";
    }
  }

  /** Check limits; automatic checks are throttled, explicit ones are not. */
  async refresh(opts: { force?: boolean } = {}): Promise<void> {
    if (this.reading) return this.reading;
    const now = this.now();
    if (!opts.force && now - this.lastAttempt < AUTO_CHECK_MS) return;
    this.lastAttempt = now;
    const generation = this.generation;
    this.reading = this.readSnapshot(generation).finally(() => {
      if (generation === this.generation) this.reading = null;
    });
    return this.reading;
  }

  /** Account timestamps come from the service. Request order breaks ties on the same reading. */
  private freshest(row: LimitAccount, previous: LimitAccount | undefined, sequence: number): LimitAccount {
    if (previous) {
      const generationDelta = (row.credentialGeneration ?? 0) - (previous.credentialGeneration ?? 0);
      const timeDelta = (row.checkedAt ?? 0) - (previous.checkedAt ?? 0);
      const order = generationDelta || timeDelta || sequence - (this.applied.get(row.id) ?? 0);
      if (order < 0) return previous;
    }
    this.applied.set(row.id, sequence);
    if (sequence >= (this.failures[row.id] ?? 0)) delete this.failures[row.id];
    return row;
  }

  private async readSnapshot(generation: number): Promise<void> {
    const sequence = ++this.sequence;
    this.loading = true;
    this.error = null;
    try {
      const [snap, budget] = await Promise.allSettled([
        this.daemon.request("daemon_call", { op: { op: "quota_snapshot" } }),
        this.daemon.request("daemon_call", { op: { op: "budget_status" } }),
      ]);
      if (generation !== this.generation) return;
      if (snap.status === "fulfilled") {
        const previous = new Map(this.snapshot?.map((row) => [row.id, row]));
        const rows = normalizeQuotaSnapshot(snap.value).map((row) => {
          const accepted = this.freshest(row, previous.get(row.id), sequence);
          previous.delete(row.id);
          return accepted;
        });
        for (const row of previous.values()) {
          if ((this.applied.get(row.id) ?? 0) > sequence) rows.push(row);
          else this.applied.delete(row.id);
        }
        this.snapshotSequence = sequence;
        this.snapshot = rows;
        this.checkedAt = this.now();
      } else {
        this.error = snap.reason instanceof Error ? snap.reason.message : String(snap.reason);
      }
      if (budget.status === "fulfilled") this.ledger = normalizeBudget(budget.value);
    } finally {
      if (generation === this.generation) this.loading = false;
    }
  }

  /**
   * Try again: asks whether an out-of-usage account is back — its quiet usage read; for an API
   * account one tiny request; for a CLI or agent tool no request at all: the oldest work
   * waiting on it runs as the check (`resumed_work`), or the next task will (`next_task`).
   * At most once a minute. Work waiting on it resumes when it is back.
   */
  async tryAgain(id: string): Promise<TryAgainResult> {
    this.trying[id] = true;
    try {
      const raw = (await this.daemon.request("daemon_call", { op: { op: "limits_try_again", instance_id: id } })) as Record<string, unknown> | null;
      const status = raw?.["status"];
      const result: TryAgainResult =
        status === "next_task"
          ? raw?.["resumed"] ? "resumed_work" : "next_task"
          : status === "back" || status === "still_out" || status === "too_soon" ? status : "failed";
      this.tried[id] = result;
      await this.refresh({ force: true });
      return result;
    } catch {
      this.tried[id] = "failed";
      return "failed";
    } finally {
      delete this.trying[id];
    }
  }

  async checkAccount(id: string): Promise<void> {
    const pending = this.inFlight.get(id);
    if (pending) return pending;
    this.checking[id] = true;
    delete this.failures[id];
    const generation = this.generation;
    const work = this.runProbe(id, generation).finally(() => {
      if (generation === this.generation) {
        this.inFlight.delete(id);
        delete this.checking[id];
      }
    });
    this.inFlight.set(id, work);
    return work;
  }

  private async runProbe(id: string, generation: number): Promise<void> {
    if (this.activeProbes < MAX_ACTIVE_PROBES) this.activeProbes++;
    else await new Promise<void>((resolve) => this.waiters.push(resolve));
    const sequence = ++this.sequence;
    try {
      if (generation !== this.generation) return;
      const result = await this.daemon.request("daemon_call", { op: { op: "quota_probe", instance_id: id } });
      if (generation !== this.generation) return;
      const response = result as {usage?: unknown; account?: unknown};
      const [updated] = normalizeQuotaSnapshot({accounts: [response.usage ?? response.account]});
      if (updated?.id !== id) return;
      const accounts = this.snapshot ?? this.accounts;
      const previous = accounts.find((row) => row.id === id);
      if (!previous && this.snapshotSequence > sequence) return;
      const accepted = this.freshest(updated, previous, sequence);
      this.snapshot = previous ? accounts.map((row) => row.id === id ? accepted : row) : [...accounts, accepted];
    } catch {
      if (generation === this.generation && sequence >= (this.applied.get(id) ?? 0)) {
        this.failures[id] = sequence;
      }
    } finally {
      const next = this.waiters.shift();
      if (next) next();
      else this.activeProbes--;
    }
  }

  async checkAll(options: {manual?: boolean} = {}): Promise<void> {
    const generation = this.generation;
    await this.refresh({force: true});
    if (generation !== this.generation) return;
    const eligible = this.accounts.filter((a) => a.checkEnabled !== false && (options.manual || a.probeSupported !== false));
    await Promise.all(eligible.map((a) => this.checkAccount(a.id)));
  }

  /** Read immediately on connection and then every five to ten minutes while connected. */
  startChecks(): () => void {
    let stopped = false;
    let running = false;
    let timer: ReturnType<typeof setTimeout>;
    const tick = () => {
      if (stopped) return;
      if (!running) {
        running = true;
        void this.checkAll().finally(() => { running = false; });
      }
      timer = setTimeout(tick, AUTO_CHECK_MS * (1 + Math.random()));
    };
    tick();
    return () => { stopped = true; clearTimeout(timer); this.reset(); };
  }

  /** Per-turn usage and API-equivalent cost totals (`provider.usage.totals`), read as stored. */
  async turnTotals(query: TotalsQuery): Promise<TotalsResult> {
    const raw = await this.daemon.request("daemon_call", { op: { op: "usage_totals", ...query } });
    return normalizeTotals(raw);
  }

  /** Banked reset credit → `provider.quota.redeem` (idempotent command id host-side). */
  async redeem(instanceId: string, creditId: string, windowId: string | null): Promise<void> {
    await this.daemon.request("daemon_call", {
      op: windowId ? { op: "quota_redeem", instance_id: instanceId, credit_id: creditId, window_id: windowId } : { op: "quota_redeem", instance_id: instanceId, credit_id: creditId },
    });
    await this.refresh({ force: true });
  }

  setOverride(model: string, patch: Partial<PriceOverride>): void {
    const next = { ...this.overrides, [model]: { ...(this.overrides[model] ?? { model }), ...patch, model } };
    this.overrides = sanitizeOverrides(next);
    saveOverrides(this.storage, this.overrides);
  }

  resetOverride(model: string): void {
    const next = { ...this.overrides };
    delete next[model];
    this.overrides = next;
    saveOverrides(this.storage, this.overrides);
  }

  /** Forget the cached reading (e.g. after a reconnect). */
  reset(): void {
    this.generation++;
    this.reading = null;
    this.loading = false;
    this.error = null;
    this.inFlight.clear();
    this.applied.clear();
    this.checking = {};
    this.failures = {};
    this.snapshot = null;
    this.ledger = null;
    this.checkedAt = null;
    this.lastAttempt = 0;
  }
}

export const usage = new UsageStore(daemon);
