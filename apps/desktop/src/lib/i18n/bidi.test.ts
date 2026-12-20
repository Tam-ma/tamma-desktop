import { describe, expect, it } from "vitest";
import { isolate } from "./bidi";

describe("isolate", () => {
  it("wraps mixed-direction text in FSI … PDI, once, and leaves empty text alone", () => {
    expect(isolate("D15-26 · خطة")).toBe("⁨D15-26 · خطة⁩");
    expect(isolate(isolate("PR #855"))).toBe("⁨PR #855⁩");
    expect(isolate("")).toBe("");
  });
});
