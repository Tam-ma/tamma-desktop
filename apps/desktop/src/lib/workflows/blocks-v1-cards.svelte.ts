/**
 * Reactive store for daemon-persisted `blocks.v1` open cards (CC8).
 *
 * Fetches `blocks_v1_list` (which the daemon scopes to the currently signed-in account) so
 * every open `blocks.v1` card is projected as a `blocks_v1_card` item in `OrcThread`, including
 * immediately after a window reload or daemon restart.
 */
import { daemon } from "../stores/daemon.svelte";
import type { BlocksV1CardItem, BlocksV1EndReportItem } from "../ipc/types";
import {
  mapBlocksV1ListToCardItems,
  type DaemonBlocksV1ListRun,
} from "./blocks-v1-map";

class BlocksV1CardsStore {
  runs = $state<DaemonBlocksV1ListRun[]>([]);
  private generation = 0;

  async refresh(): Promise<void> {
    const gen = ++this.generation;
    try {
      const res = (await daemon.call({ op: "blocks_v1_list" })) as
        | { runs?: DaemonBlocksV1ListRun[] }
        | undefined;
      if (this.generation !== gen) return;
      if (res && Array.isArray(res.runs)) {
        this.runs = res.runs;
      }
    } catch {
      // Keep last known runs on transient daemon disconnect.
    }
  }

  clear(): void {
    this.generation += 1;
    this.runs = [];
  }

  applyOpenCardUpdate(runId: string, rawCard: unknown, rawLastAnswer?: unknown): void {
    const idx = this.runs.findIndex((r) => r.run_id === runId);
    if (idx < 0) return;
    const prev = this.runs[idx]!;
    const nextCard =
      rawCard && typeof rawCard === "object"
        ? (rawCard as { created_at?: string } & Record<string, unknown>)
        : null;
    const prevCardId =
      prev.open_card && typeof prev.open_card["card_id"] === "string"
        ? prev.open_card["card_id"]
        : null;
    const nextCardId =
      nextCard && typeof nextCard["card_id"] === "string" ? nextCard["card_id"] : null;
    if (prevCardId === nextCardId && nextCard !== null) {
      return;
    }
    const next = [...this.runs];
    next[idx] = {
      ...prev,
      open_card: nextCard,
      ...(rawLastAnswer !== undefined ? { last_answer: rawLastAnswer } : {}),
    };
    this.runs = next;
  }

  async markReportSeen(runId: string): Promise<void> {
    await daemon.call({ op: "blocks_v1_report_seen", run_id: runId });
    await this.refresh();
  }

  inProject(projectId: string | null | undefined): (BlocksV1CardItem | BlocksV1EndReportItem)[] {
    return mapBlocksV1ListToCardItems(this.runs, projectId);
  }
}

export const blocksV1Cards = new BlocksV1CardsStore();
