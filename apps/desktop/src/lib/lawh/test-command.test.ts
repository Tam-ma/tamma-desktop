import { describe, expect, it } from "vitest";
import { commandCandidates, commandText } from "./test-command";

describe("test command candidates", () => {
  it("shows each suggested command as typed text, once", () => {
    expect(
      commandCandidates([
        ["npm", "run", "test"],
        ["cargo", "test"],
        ["npm", "run", "test"],
        [],
        ["bad", 1],
        "npm test",
      ]),
    ).toEqual(["npm run test", "cargo test"]);
    expect(commandCandidates(null)).toEqual([]);
  });

  it("quotes only the arguments that need it", () => {
    expect(commandText(["go", "test", "./..."])).toBe("go test ./...");
    expect(commandText(["pytest", "-k", "not slow"])).toBe("pytest -k 'not slow'");
    expect(commandText(["echo", "it's"])).toBe("echo 'it'\\''s'");
  });
});
