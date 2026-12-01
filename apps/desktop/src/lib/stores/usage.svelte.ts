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
import { loadOverrides, sanitizeOverrides, saveOverrides, type PriceOverride } from "../usage/model";
import { daemon, type DaemonStore } from "./daemon.svelte";

export const AUTO_CHECK_MS = 5 * 60_000;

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

  /** Snapshot accounts, or the projected accounts until the first reading lands. */
  accounts: LimitAccount[] = $derived.by(() => this.snapshot ?? this.daemon.state.accounts.map(fromProjected));
  pools: ProviderPool[] = $derived.by(() => poolLimits(this.accounts));

  private reading: Promise<void> | null = null;
  private inFlight = new Map<string, Promise<void>>();
  checking = $state<Record<string, boolean>>({});
  failures = $state<Record<string, string>>({});
  private lastAttempt = 0;
  private readonly daemon: DaemonStore;
  private readonly storage: Storage | null;
  private readonly now: () => number;

  constructor(daemon: DaemonStore, storage: Storage | null = safeStorage(), now: () => number = Date.now) {
    this.daemon = daemon;
    this.storage = storage;
    this.now = now;
    this.overrides = loadOverrides(storage);
  }

  /** Check limits; automatic checks are throttled, explicit ones are not. */
  async refresh(opts: { force?: boolean } = {}): Promise<void> {
    if (this.reading) return this.reading;
    const now = this.now();
    if (!opts.force && now - this.lastAttempt < AUTO_CHECK_MS) return;
    this.lastAttempt = now;
    this.reading = this.readSnapshot().finally(() => { this.reading = null; });
    return this.reading;
  }

  private async readSnapshot(): Promise<void> {
    this.loading = true;
    this.error = null;
    try {
      const [snap, budget] = await Promise.allSettled([
        this.daemon.request("daemon_call", { op: { op: "quota_snapshot" } }),
        this.daemon.request("daemon_call", { op: { op: "budget_status" } }),
      ]);
      if (snap.status === "fulfilled") {
        this.snapshot = normalizeQuotaSnapshot(snap.value);
        this.checkedAt = this.now();
      } else {
        this.error = snap.reason instanceof Error ? snap.reason.message : String(snap.reason);
      }
      if (budget.status === "fulfilled") this.ledger = normalizeBudget(budget.value);
    } finally {
      this.loading = false;
    }
  }

  async checkAccount(id: string): Promise<void> {
    const pending = this.inFlight.get(id);
    if (pending) return pending;
    this.checking[id] = true;
    delete this.failures[id];
    const work = this.daemon.request("daemon_call", { op: { op: "quota_probe", instance_id: id } })
      .then((result) => {
        const response = result as {usage?: unknown; account?: unknown};
        const [updated] = normalizeQuotaSnapshot({accounts: [response.usage ?? response.account]});
        if (updated) {
          const accounts = this.snapshot ?? this.accounts;
          this.snapshot = accounts.some((a) => a.id === id)
            ? accounts.map((a) => a.id === id ? updated : a)
            : [...accounts, updated];
        }
      })
      .catch((error: unknown) => { this.failures[id] = error instanceof Error ? error.message : String(error); })
      .finally(() => { this.inFlight.delete(id); delete this.checking[id]; });
    this.inFlight.set(id, work);
    return work;
  }

  async checkAll(): Promise<void> {
    await this.refresh({force: true});
    await Promise.all(this.accounts.filter((a) => a.checkEnabled !== false).map((a) => this.checkAccount(a.id)));
  }

  /** Read immediately on connection and then every five to ten minutes while connected. */
  startChecks(): () => void {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const tick = () => {
      if (stopped) return;
      void this.checkAll();
      timer = setTimeout(tick, AUTO_CHECK_MS * (1 + Math.random()));
    };
    tick();
    return () => { stopped = true; clearTimeout(timer); };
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
    this.snapshot = null;
    this.ledger = null;
    this.checkedAt = null;
    this.lastAttempt = 0;
  }
}

export const usage = new UsageStore(daemon);
