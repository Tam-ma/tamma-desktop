import { afterEach, expect, it, vi } from "vitest";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { loadInstalledSdk, SDK_PACKAGE, versionOf } from "../src/sdk.js";

afterEach(() => {
  vi.doUnmock(SDK_PACKAGE);
  vi.doUnmock(SDK_PACKAGE + "/package.json");
  vi.resetModules();
});

it("loads the SDK and reads its version when package metadata is exported", async () => {
  vi.doMock(SDK_PACKAGE, () => ({ query: () => ["scripted message"] }));
  vi.doMock(SDK_PACKAGE + "/package.json", () => ({ default: { version: "1.2.3" } }));
  const { sdk, version } = await loadInstalledSdk();
  expect(version).toBe("1.2.3");
  expect(Reflect.apply(sdk.query, sdk, [])).toEqual(["scripted message"]);
});

it("keeps the default SDK export usable without package metadata", async () => {
  vi.doMock(SDK_PACKAGE, () => ({ query: undefined, default: { query: () => [] } }));
  vi.doMock(SDK_PACKAGE + "/package.json", () => { throw new Error("unexported"); });
  const { sdk, version } = await loadInstalledSdk();
  expect(version).toBeNull();
  expect(Reflect.apply(sdk.query, sdk, [])).toEqual([]);
});

it("reports a missing optional SDK", async () => {
  vi.doMock(SDK_PACKAGE, () => { throw new Error("unavailable"); });
  await expect(loadInstalledSdk()).rejects.toThrow("not installed");
});

it("leaves the version unknown when package metadata omits a version", async () => {
  vi.doMock(SDK_PACKAGE, () => ({ query: () => [] }));
  vi.doMock(SDK_PACKAGE + "/package.json", () => ({ default: {} }));
  expect((await loadInstalledSdk()).version).toBeNull();
});

it("reads a Claude Code program's own version", async () => {
  const dir = mkdtempSync(join(tmpdir(), "bridge-version-"));
  try {
    const says = async (name: string, script: string) => {
      const file = join(dir, name);
      writeFileSync(file, script);
      return versionOf(file);
    };
    expect(await says("a.cjs", 'console.log("2.1.300 (Claude Code)")')).toBe("2.1.300");
    expect(await says("b.cjs", 'console.log("hello")')).toBeNull();
    expect(await says("c.cjs", 'console.log("2.1.300"); process.exit(1)')).toBeNull();
    expect(await versionOf(join(dir, "none"))).toBeNull();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

it("reads the version of the Claude Code that comes with the installed SDK", () => {
  const dir = mkdtempSync(join(tmpdir(), "bridge-bundled-"));
  try {
    const sdk = join(dir, "node_modules", SDK_PACKAGE);
    mkdirSync(sdk, { recursive: true });
    writeFileSync(join(sdk, "index.mjs"), "export const query = () => [];");
    const source = readFileSync(fileURLToPath(new URL("../src/sdk.ts", import.meta.url)), "utf8");
    const compilerOptions = { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 };
    writeFileSync(join(dir, "sdk.mjs"), ts.transpileModule(source, { compilerOptions }).outputText);
    writeFileSync(
      join(dir, "main.mjs"),
      'import { loadInstalledSdk } from "./sdk.mjs"; console.log((await loadInstalledSdk()).claudeVersion);',
    );
    const says = (manifest: object) => {
      const base = { version: "0.9.9", type: "module", exports: { ".": "./index.mjs" } };
      writeFileSync(join(sdk, "package.json"), JSON.stringify({ ...base, ...manifest }));
      return execFileSync(process.execPath, [join(dir, "main.mjs")], { encoding: "utf8" }).trim();
    };
    expect(says({ claudeCodeVersion: "2.1.300" })).toBe("2.1.300");
    expect(says({})).toBe("null");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
