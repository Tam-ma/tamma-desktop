import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { expect, it, vi } from "vitest";

it("reports the offending nested file and line, and accepts the corrected tree", async () => {
  const root = mkdtempSync(join(import.meta.dirname, "../node_modules/.opacity-"));
  const app = join(root, "apps/relay");
  const file = join(app, "src/feature/reader.ts");
  const cli = join(app, "scripts/opacity-gate.ts");
  const argv = process.argv;
  const exitCode = process.exitCode;
  const lines: string[] = [];
  const stdout = vi.spyOn(process.stdout, "write").mockImplementation(value => { lines.push(String(value)); return true; });
  vi.doMock("node:url", async original => {
    const url = await original<typeof import("node:url")>();
    return { ...url, fileURLToPath: (input: string | URL) => String(input).endsWith("/scripts/opacity-gate.ts") ? cli : url.fileURLToPath(input) };
  });
  try {
    for (const path of ["apps/relay/src/feature", "packages/saqr-relay/src", "packages/saqr-protocol/src"]) {
      mkdirSync(join(root, path), { recursive: true });
    }
    writeFileSync(file, 'export {};\nimport "node:crypto";');
    process.argv = [argv[0]!, cli];
    await import("../scripts/opacity-gate.js");
    expect(process.exitCode).toBe(1);
    expect(lines.join("")).toContain("feature/reader.ts:2 [crypto-import]");
    writeFileSync(file, "export const value = 1;");
    vi.resetModules();
    lines.length = 0;
    process.exitCode = 0;
    await import("../scripts/opacity-gate.js");
    expect(process.exitCode).toBe(0);
    expect(lines.join("")).toContain("1 files clean");
  } finally {
    stdout.mockRestore();
    process.exitCode = exitCode;
    process.argv = argv;
    vi.doUnmock("node:url");
    rmSync(root, { recursive: true, force: true });
  }
});

it("checks nested template expressions and skips non-TypeScript files in an explicit source tree", async () => {
  const { scanDirectory } = await import("../scripts/opacity-gate.js");
  const dir = mkdtempSync(join(import.meta.dirname, "../node_modules/.opacity-"));
  try {
    writeFileSync(join(dir, "notes.txt"), "console.log(1)");
    writeFileSync(join(dir, "render.ts"), 'const title = `Count: ${({ n: console.log(1) }).n}`;');
    const result = scanDirectory(dir);
    expect(result.files).toEqual(["render.ts"]);
    expect(result.violations).toEqual([expect.objectContaining({ file: "render.ts", line: 1, rule: "console" })]);
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

it("applies an inline crypto-import allowance to its adjacent import only", async () => {
  const { scanSource } = await import("../scripts/opacity-gate.js");
  const source = [
    "// opacity-allow(crypto-import): fixture for the local audit",
    'import "node:crypto";',
    'import "node:crypto";',
  ].join("\n");
  expect(scanSource("example.ts", source)).toEqual([
    { file: "example.ts", line: 3, rule: "crypto-import", excerpt: 'import "node:crypto";' },
  ]);
});
