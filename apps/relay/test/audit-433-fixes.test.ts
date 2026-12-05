import { expect, it } from "vitest";
import { BucketRegistry } from "@tamma/saqr-relay/rate-limit";

it("rejects zero and non-positive-integer capacities cleanly with RangeError", () => {
  for (const invalid of [0, -1, -100, 0.5, 1.5, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
    expect(() => new BucketRegistry(invalid)).toThrow(RangeError);
  }
});

it("enforces positive integer capacity bounds without exceeding maxEntries", () => {
  const spec = { burst: 1, ratePerSec: 1 };
  const registry = new BucketRegistry(1);
  registry.get("one", spec, 0);
  expect(registry.size).toBe(1);
  registry.get("two", spec, 0);
  expect(registry.size).toBe(1);
});
