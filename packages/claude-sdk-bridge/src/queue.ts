/** A push-based async iterable: the SDK's streaming prompt input. */
export class AsyncQueue<T> implements AsyncIterable<T> {
  readonly #items: IteratorYieldResult<T>[] = [];
  readonly #waiters: Array<(r: IteratorResult<T>) => void> = [];
  #closed = false;

  get closed(): boolean {
    return this.#closed;
  }

  /** Enqueues `item`; returns `false` once the queue is closed. */
  push(item: T): boolean {
    if (this.#closed) return false;
    const waiter = this.#waiters.shift();
    const result = { value: item, done: false } satisfies IteratorYieldResult<T>;
    if (waiter) waiter(result);
    else this.#items.push(result);
    return true;
  }

  /** Ends the stream after any buffered items drain. */
  close(): void {
    if (this.#closed) return;
    this.#closed = true;
    for (const waiter of this.#waiters.splice(0)) waiter({ value: undefined, done: true });
  }

  [Symbol.asyncIterator](): AsyncIterator<T> {
    return {
      next: (): Promise<IteratorResult<T>> => {
        const item = this.#items.shift();
        if (item !== undefined) return Promise.resolve(item);
        if (this.#closed) return Promise.resolve({ value: undefined, done: true });
        return new Promise((resolve) => this.#waiters.push(resolve));
      },
      return: (): Promise<IteratorResult<T>> => {
        this.close();
        return Promise.resolve({ value: undefined, done: true });
      },
    };
  }
}
