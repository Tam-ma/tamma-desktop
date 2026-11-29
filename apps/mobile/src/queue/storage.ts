/**
 * Durable queue storage. The engine persists after every mutation, so a
 * process death between enqueue and replay loses nothing ("durable" means
 * reboot-survivable). On device the snapshot is sealed with a device-held
 * at-rest key before it touches SQLite (MOBILE-REMOTE §1).
 */

import type { QueueItem } from "./engine";

export interface DurableQueueStorage {
  load(): Promise<readonly QueueItem[]>;
  save(items: readonly QueueItem[]): Promise<void>;
}

/**
 * Serialises to a string exactly like the on-device store, so tests can
 * "kill the process" (drop the engine) and reopen from the same bytes.
 */
export class SerializedMemoryStorage implements DurableQueueStorage {
  #blob: string | null = null;
  writes = 0;

  async load(): Promise<readonly QueueItem[]> {
    return this.#blob === null ? [] : (JSON.parse(this.#blob) as QueueItem[]);
  }

  async save(items: readonly QueueItem[]): Promise<void> {
    this.#blob = JSON.stringify(items);
    this.writes += 1;
  }

  /** The raw persisted bytes (for at-rest assertions). */
  get raw(): string | null {
    return this.#blob;
  }
}
