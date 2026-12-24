import { describe, expect, it } from "vitest";
import { plainFlowKind } from "./projection";

describe("spec flow labels", () => {
  it("names the spec flow plainly", () => {
    expect(plainFlowKind("adl.spec")).toBe("Write the spec");
  });

  it("names the design flow plainly", () => {
    expect(plainFlowKind("adl.design")).toBe("Design the system");
  });
});
