import { Readable } from "node:stream";
import { expect, it, vi } from "vitest";

it("writes the fatal start error to stdout and sets the process exit status", async () => {
  vi.doMock("node:readline", async importOriginal => {
    const readline = await importOriginal<typeof import("node:readline")>();
    return { createInterface: () => readline.createInterface({ input: Readable.from(["invalid\n"]) }) };
  });
  vi.doMock("../src/sdk.js", () => ({ loadInstalledSdk: async () => ({ sdk: {}, version: null }) }));
  const out: string[] = [];
  const previous = process.exitCode;
  const stdout = vi.spyOn(process.stdout, "write").mockImplementation(chunk => { out.push(String(chunk)); return true; });
  try {
    await import("../src/main.js");
    expect(process.exitCode).toBe(1);
    expect(out.join("").trim().split("\n").map(s => JSON.parse(s))).toEqual([
      { type: "ready", protocol: 1, sdkVersion: null },
      { type: "error", message: "frame is not valid JSON" },
      { type: "done" },
    ]);
  } finally {
    stdout.mockRestore();
    process.exitCode = previous;
    vi.doUnmock("node:readline");
    vi.doUnmock("../src/sdk.js");
  }
});
