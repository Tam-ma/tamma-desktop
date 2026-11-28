// @vitest-environment node
/**
 * Static guard for the Svelte 5 anti-leak rules (DESKTOP-UI-UX-DESIGN §2):
 * only the Tauri transport may subscribe to host events, and virtualized
 * lists must be keyed.
 */
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const SRC = fileURLToPath(new URL("..", import.meta.url));

function walk(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}

const sources = walk(SRC)
  .filter((p) => /\.(ts|svelte)$/.test(p) && !/\.test\.ts$/.test(p) && !p.includes(`${sep}test${sep}`))
  .map((p) => ({ path: relative(SRC, p).split(sep).join("/"), text: readFileSync(p, "utf8") }));

/** Drop comments so prose about the rules (e.g. "never `listen()`") is not flagged. */
function code(text: string): string {
  return text
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/(^|[^:])\/\/.*$/gm, "$1");
}

describe("anti-leak architecture", () => {
  it("scans the app sources", () => {
    expect(sources.length).toBeGreaterThan(20);
  });

  it("allows Tauri event subscriptions only in the transport module", () => {
    const offenders = sources
      .filter((s) => /@tauri-apps\/api\/event/.test(code(s.text)) || /\blisten\s*[<(]/.test(code(s.text)))
      .map((s) => s.path);
    expect(offenders).toEqual(["lib/ipc/tauri-transport.ts"]);
  });

  it("never uses svelte transitions on streaming rows", () => {
    const rows = sources.filter((s) => /(OrcRow|VirtualStream|SubThreadView|InterventionCard)\.svelte$/.test(s.path));
    expect(rows.length).toBe(4);
    for (const r of rows) expect(r.text).not.toMatch(/\b(transition|in|out|animate):/);
  });

  it("keys every {#each} block", () => {
    const unkeyed = sources
      .filter((s) => s.path.endsWith(".svelte"))
      .flatMap((s) => [...code(s.text).matchAll(/\{#each .*$/gm)].map((m) => ({ path: s.path, block: m[0].trim() })))
      .filter(({ block }) => !/\([^()]+\)\s*\}$/.test(block));
    expect(unkeyed).toEqual([]);
  });
});
