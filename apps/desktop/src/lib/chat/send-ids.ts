import { toTransportError } from "../ipc/transport";

const STORAGE_KEY = "tamma.desktop.send-ids.v1";

/** The daemon says the id no longer stands for this message: it was removed, or is another one. */
const SPENT: readonly string[] = ["CHAT.QUEUE.REMOVED", "CHAT.QUEUE.COMMAND_REUSED"];

/** A short print of `content` (cyrb53), so that the words themselves are not stored again. */
function print(content: string): string {
  let a = 0xdeadbeef;
  let b = 0x41c6ce57;
  for (let i = 0; i < content.length; i++) {
    const c = content.charCodeAt(i);
    a = Math.imul(a ^ c, 2654435761);
    b = Math.imul(b ^ c, 1597334677);
  }
  a = Math.imul(a ^ (a >>> 16), 2246822507) ^ Math.imul(b ^ (b >>> 13), 3266489909);
  b = Math.imul(b ^ (b >>> 16), 2246822507) ^ Math.imul(a ^ (a >>> 13), 3266489909);
  return `${content.length}.${4294967296 * (2097151 & b) + (a >>> 0)}`;
}

/**
 * One command id per message until the daemon has acknowledged it (#976 A): a second press
 * after a lost acknowledgement is the same message, which the daemon stores once. Other words,
 * files or model are another message. Kept across an app restart, like the draft it belongs to.
 */
export class SendIds {
  readonly #storage: Storage | null;
  readonly #open: Map<string, { content: string; id: string }>;

  constructor(storage: Storage | null = null) {
    this.#storage = storage;
    this.#open = new Map();
    try {
      const raw: unknown = JSON.parse(storage?.getItem(STORAGE_KEY) ?? "[]");
      for (const entry of Array.isArray(raw) ? raw : []) {
        const [slot, content, id] = Array.isArray(entry) ? entry : [];
        if (typeof slot === "string" && typeof content === "string" && typeof id === "string") this.#open.set(slot, { content, id });
      }
    } catch {
      // Nothing readable is kept: the next press is a new message.
    }
  }

  /** The id for what `slot` (a project's message box, or its late edit) sends now. */
  idFor(slot: string, content: string): string {
    const printed = print(content);
    const open = this.#open.get(slot);
    if (open?.content === printed) return open.id;
    const id = crypto.randomUUID();
    this.#open.set(slot, { content: printed, id });
    this.#keep();
    return id;
  }

  /** The daemon has it: the same words again are a new message. */
  acknowledged(slot: string): void {
    this.#open.delete(slot);
    this.#keep();
  }

  /**
   * Sends `content` from `slot` with its id, and once more with a new one when the daemon says
   * that id is spent: the person pressed Send on words that are stored nowhere.
   */
  async send(slot: string, content: string, run: (id: string) => Promise<void>): Promise<void> {
    try {
      await run(this.idFor(slot, content));
    } catch (cause) {
      if (!SPENT.includes(toTransportError(cause).code)) throw cause;
      this.acknowledged(slot);
      await run(this.idFor(slot, content));
    }
    this.acknowledged(slot);
  }

  #keep(): void {
    try {
      this.#storage?.setItem(STORAGE_KEY, JSON.stringify([...this.#open].map(([slot, o]) => [slot, o.content, o.id])));
    } catch {
      // No room: the ids live as long as the app does.
    }
  }
}

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

export const sendIds = new SendIds(safeStorage());

/** What was typed into `current` since it held `sent`; all of it when `sent` was changed. */
export function addedSince(sent: string, current: string): string {
  let head = 0;
  while (head < sent.length && sent[head] === current[head]) head++;
  let tail = 0;
  while (tail < sent.length - head && sent[sent.length - 1 - tail] === current[current.length - 1 - tail]) tail++;
  if (head + tail < sent.length) return current;
  return current.slice(head, current.length - tail).trimStart();
}
