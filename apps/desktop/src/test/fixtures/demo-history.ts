/**
 * Deterministic demo history for the labelled demo daemon: 90 days of
 * multi-provider / multi-account token usage, turn checkpoints and a context
 * window. Seeded so tests and screenshots are stable relative to `now`.
 */
import type { Checkpoint } from "../../lib/inspect/pr";
import type { ContextWindow } from "../../lib/usage/limits";
import type { UsageRecord } from "../../lib/usage/model";

/** mulberry32: tiny seeded PRNG. */
export function seeded(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

interface Source {
  provider: string;
  account: string;
  environment: string;
  models: { id: string; weight: number; fast?: number; reported?: boolean }[];
  /** Mean turns per day. */
  rate: number;
  /** Mean input tokens per turn. */
  size: number;
  cache: number;
}

const SOURCES: readonly Source[] = [
  {
    provider: "claude",
    account: "Max · work",
    environment: "MacBook Pro",
    models: [
      { id: "claude-opus-5-5", weight: 0.45, fast: 0.2 },
      { id: "claude-sonnet-5-5", weight: 0.45, fast: 0.1 },
      { id: "claude-opus-5-5-preview", weight: 0.1 },
    ],
    rate: 9,
    size: 42_000,
    cache: 0.72,
  },
  {
    provider: "claude",
    account: "Max · personal",
    environment: "Build VPS",
    models: [
      { id: "claude-sonnet-5-5", weight: 0.7 },
      { id: "claude-haiku-5-5", weight: 0.3 },
    ],
    rate: 4,
    size: 26_000,
    cache: 0.64,
  },
  { provider: "codex", account: "Pro", environment: "MacBook Pro", models: [{ id: "astra-codex-2", weight: 1, fast: 0.25 }], rate: 6, size: 38_000, cache: 0.58 },
  { provider: "kimi", account: "Team", environment: "Build VPS", models: [{ id: "kimi-k3", weight: 1 }], rate: 3, size: 30_000, cache: 0.4 },
  { provider: "gemini", account: "Ultra", environment: "MacBook Pro", models: [{ id: "gemini-3-pro", weight: 1 }], rate: 2, size: 55_000, cache: 0.35 },
  { provider: "antigravity", account: "Workspace", environment: "MacBook Pro", models: [{ id: "antigravity-agent-1", weight: 1, reported: true }], rate: 1.5, size: 34_000, cache: 0.3 },
  { provider: "opencode", account: "Go", environment: "Build VPS", models: [{ id: "opencode-go-mini", weight: 1 }], rate: 1, size: 18_000, cache: 0.2 },
  { provider: "cursor", account: "Pro", environment: "MacBook Pro", models: [{ id: "cursor-auto", weight: 1 }], rate: 2.5, size: 22_000, cache: 0.5 },
];

const HOUR = 3_600_000;

export function demoUsageHistory(now: number, days = 90): UsageRecord[] {
  const rnd = seeded(20261128);
  const out: UsageRecord[] = [];
  let id = 0;
  for (let d = days - 1; d >= 0; d--) {
    const dayStart = now - (d + 1) * 24 * HOUR;
    for (const src of SOURCES) {
      // Recent weeks are busier (the project ramped up).
      const ramp = 0.55 + 0.45 * (1 - d / days);
      const turns = Math.max(0, Math.round(src.rate * ramp * (0.4 + rnd() * 1.2)));
      const session = `${src.provider}-${d}-${Math.floor(rnd() * 3)}`;
      for (let i = 0; i < turns; i++) {
        let pick = rnd();
        const model = src.models.find((m) => (pick -= m.weight) <= 0) ?? src.models[0];
        if (!model) continue;
        const size = src.size * (0.4 + rnd() * 1.3);
        const cacheRead = Math.round(size * src.cache * (0.7 + rnd() * 0.3));
        const input = Math.round(size - cacheRead);
        const output = Math.round(size * (0.05 + rnd() * 0.08));
        const cacheWrite = Math.round(input * 0.15 * rnd());
        const speed = model.fast && rnd() < model.fast ? "fast" : "standard";
        out.push({
          id: `u-${id++}`,
          at: Math.round(dayStart + rnd() * 24 * HOUR),
          provider: src.provider,
          account: src.account,
          environment: src.environment,
          model: model.id,
          input,
          output,
          cacheRead,
          cacheWrite,
          speed,
          session,
          reportedUsd: model.reported ? Math.round((input + output) * 0.0000021 * 100) / 100 : null,
        });
      }
    }
  }
  return out.sort((a, b) => a.at - b.at);
}

export function demoCheckpoints(now: number): Checkpoint[] {
  const t = (m: number) => now - m * 60_000;
  return [
    { id: "cp-turn-7", worktreeId: "wt-d5-1", turnId: "7", state: "sealed", at: t(6), label: "Turn 7 · @astra · navigation guard", attributionClean: true },
    { id: "cp-turn-6", worktreeId: "wt-d5-1", turnId: "6", state: "sealed", at: t(22), label: "Turn 6 · @claude · dock split", attributionClean: true },
    { id: "cp-turn-5", worktreeId: "wt-d5-1", turnId: "5", state: "sealed", at: t(48), label: "Turn 5 · @astra · CSP", attributionClean: false },
    { id: "cp-turn-8", worktreeId: "wt-d5-1", turnId: "8", state: "open", at: t(1), label: "Turn 8 · @claude · in progress", attributionClean: true },
  ];
}

export function demoContext(): ContextWindow {
  return { usedTokens: 118_400, limitTokens: 200_000, compactAtTokens: 160_000 };
}
