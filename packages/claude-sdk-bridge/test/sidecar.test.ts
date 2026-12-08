import { spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

// Exercise the emitted bin in an isolated package with a scripted optional SDK.
it("writes the ready, SDK result and done frames on stdout of the packaged sidecar", () => {
  const root = fileURLToPath(new URL("..", import.meta.url));
  const dir = mkdtempSync(join(root, "node_modules", ".sidecar-"));
  try {
    const tsc = createRequire(import.meta.url).resolve("typescript/bin/tsc");
    const build = spawnSync(process.execPath, [tsc, "-p", "tsconfig.build.json", "--outDir", dir], { cwd: root, encoding: "utf8" });
    expect(build.status, build.stdout + build.stderr).toBe(0);
    writeFileSync(join(dir, "package.json"), JSON.stringify({ type: "module" }));
    const sdkDir = join(dir, "node_modules", "@anthropic-ai", "claude-agent-sdk");
    mkdirSync(sdkDir, { recursive: true });
    writeFileSync(join(sdkDir, "package.json"), JSON.stringify({
      type: "module", version: "1.0.0", exports: { ".": "./index.js", "./package.json": "./package.json" },
    }));
    writeFileSync(join(sdkDir, "index.js"), [
      "export async function* query({ prompt }) {",
      "  const { value } = await prompt[Symbol.asyncIterator]().next();",
      '  yield { type: "result", text: value.message.content[0].text };',
      "}",
    ].join("\n"));
    const cli = spawnSync(process.execPath, [join(dir, "main.js")], {
      input: JSON.stringify({ type: "start", protocol: 2, prompt: "hello", model: "scripted" }) + "\n",
      encoding: "utf8", timeout: 5000,
    });
    expect(cli.status, cli.stderr).toBe(0);
    expect(cli.stdout.trimEnd().split("\n").map(line => JSON.parse(line))).toEqual([
      { type: "ready", protocol: 2, sdkVersion: "1.0.0" },
      { type: "sdk_message", message: { type: "result", text: "hello" } },
      { type: "done" },
    ]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}, 30_000);
