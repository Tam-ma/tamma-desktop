import { expect, it } from "vitest";
import { AsyncQueue } from "../src/queue.js";

it("delivers to pending readers in order and wakes the rest on return", async () => {
  const queue = new AsyncQueue<string>();
  const reader = queue[Symbol.asyncIterator]();
  const pending = [reader.next(), reader.next(), reader.next()];
  queue.push("first");
  queue.push("second");
  expect(queue.closed).toBe(false);
  await reader.return!();
  expect(await Promise.all(pending)).toEqual([
    { done: false, value: "first" }, { done: false, value: "second" }, { done: true, value: undefined },
  ]);
  queue.close();
  expect(queue.closed).toBe(true);
  expect(queue.push("late")).toBe(false);
});

it("drains buffered items before signalling EOF", async () => {
  const queue = new AsyncQueue<number>();
  queue.push(0);
  queue.push(2);
  queue.close();
  const received = [];
  for await (const n of queue) received.push(n);
  expect(received).toEqual([0, 2]);
});

// BUG: the reader uses undefined as its empty-buffer sentinel.
it.fails("delivers a buffered undefined value before EOF", async () => {
  const queue = new AsyncQueue<undefined>();
  queue.push(undefined);
  queue.close();
  expect(await queue[Symbol.asyncIterator]().next()).toEqual({ done: false, value: undefined });
});
