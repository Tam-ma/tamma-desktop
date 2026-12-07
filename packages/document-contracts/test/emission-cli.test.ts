import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { expect, it, vi } from "vitest";
import { PACKAGE_ROOT, SCHEMAS_DIR } from "./helpers.js";

it("detects schema drift without rewriting and repairs only schema artifacts on emit", async () => {
  const dir = mkdtempSync(join(PACKAGE_ROOT, "node_modules", ".emit-"));
  const schemas = join(dir, "schemas");
  const args = process.argv;
  const log = vi.spyOn(console, "log").mockImplementation(() => {});
  const error = vi.spyOn(console, "error").mockImplementation(() => {});
  const exit = vi.spyOn(process, "exit").mockImplementation(code => { throw new Error("exit " + code); });
  // Redirect just the CLI's module-relative output location into this disposable package.
  vi.doMock("node:url", async original => {
    const url = await original<typeof import("node:url")>();
    return { ...url, fileURLToPath: (input: string | URL) => String(input).endsWith("/scripts/emit-schemas.ts")
      ? join(dir, "scripts", "emit-schemas.ts") : url.fileURLToPath(input) };
  });
  async function run(...flags: string[]) {
    vi.resetModules();
    process.argv = [...args.slice(0, 2), ...flags];
    await import("../scripts/emit-schemas.js");
  }
  try {
    await run();
    const name = "plan.schema.json";
    const file = join(schemas, name);
    const orphan = join(schemas, "obsolete.schema.json");
    const other = join(schemas, "notes.txt");
    expect(readFileSync(file, "utf8")).toBe(readFileSync(join(SCHEMAS_DIR, name), "utf8"));
    writeFileSync(file, "old");
    rmSync(join(schemas, "review.schema.json"));
    writeFileSync(orphan, "{}");
    writeFileSync(other, "keep");
    await expect(run("--check")).rejects.toThrow("exit 1");
    const diagnostic = error.mock.calls.flat().join("\n");
    for (const finding of ["stale: schemas/plan", "missing: schemas/review", "orphaned: schemas/obsolete"]) expect(diagnostic).toContain(finding);
    expect(readFileSync(file, "utf8")).toBe("old");
    await run();
    await run("--check");
    expect(readFileSync(file, "utf8")).toBe(readFileSync(join(SCHEMAS_DIR, name), "utf8"));
    expect(existsSync(orphan)).toBe(false);
    expect(readFileSync(other, "utf8")).toBe("keep");
  } finally {
    process.argv = args;
    vi.doUnmock("node:url");
    log.mockRestore();
    error.mockRestore();
    exit.mockRestore();
    rmSync(dir, { recursive: true, force: true });
  }
});
