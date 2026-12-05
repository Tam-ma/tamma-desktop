import { afterEach, expect, it, vi } from "vitest";
import { canonicalSystemToolId, missingToolFromError, resolveToolOs } from "./install-links";

afterEach(() => vi.unstubAllGlobals());

it.each([
  ["GitHub CLI could not be found", "gh"],
  [{ message: "gh not found" }, "gh"],
  [{ code: null, message: "`/bin/rustc` was not found" }, "cargo"],
  [new Error("`python3` was not found"), "python"],
  [{ message: 404 }, null],
  [{ message: null }, null],
  [{}, null],
  [null, null],
  [false, null],
  ["", null],
] as const)("identifies install guidance from %j", (error, tool) => {
  expect(missingToolFromError(error)).toBe(tool);
});

it("chooses the platform default when the browser identification is unavailable", () => {
  vi.stubGlobal("navigator", undefined);
  expect(resolveToolOs(null)).toBe("linux");
  expect(resolveToolOs("win64")).toBe("windows");
  expect(canonicalSystemToolId(undefined)).toBeNull();
});
