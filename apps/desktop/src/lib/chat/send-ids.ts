/**
 * One command id per message until the daemon has acknowledged it (#976 A): a second press
 * after a lost acknowledgement is the same message, which the daemon stores once. Other words
 * or files are another message.
 */
export class SendIds {
  readonly #open = new Map<string, { content: string; id: string }>();

  /** The id for what `slot` (a project's message box, or its late edit) sends now. */
  idFor(slot: string, content: string): string {
    const open = this.#open.get(slot);
    if (open?.content === content) return open.id;
    const id = crypto.randomUUID();
    this.#open.set(slot, { content, id });
    return id;
  }

  /** The daemon has it: the same words again are a new message. */
  acknowledged(slot: string): void {
    this.#open.delete(slot);
  }
}

export const sendIds = new SendIds();

/** What was typed into `current` since it held `sent`; all of it when `sent` was changed. */
export function addedSince(sent: string, current: string): string {
  let head = 0;
  while (head < sent.length && sent[head] === current[head]) head++;
  let tail = 0;
  while (tail < sent.length - head && sent[sent.length - 1 - tail] === current[current.length - 1 - tail]) tail++;
  if (head + tail < sent.length) return current;
  return current.slice(head, current.length - tail).trimStart();
}
