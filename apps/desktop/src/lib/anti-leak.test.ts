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

const COMMENTS: ReadonlyArray<{ open: string; close: string }> = [
  { open: "/*", close: "*/" },
  { open: "<!--", close: "-->" },
  // Line comments, but not the `//` in `https://` (handled below).
  { open: "//", close: "\n" },
];

/** One left-to-right scan that drops block, HTML and line comments. */
function stripCommentsOnce(text: string): string {
  let out = "";
  let i = 0;
  scan: while (i < text.length) {
    for (const { open, close } of COMMENTS) {
      if (!text.startsWith(open, i)) continue;
      if (open === "//" && text[i - 1] === ":") break;
      const end = text.indexOf(close, i + open.length);
      if (end === -1) break scan; // unterminated comment runs to EOF
      // Keep the newline that ends a line comment so line structure survives.
      i = close === "\n" ? end : end + close.length;
      continue scan;
    }
    out += text[i];
    i += 1;
  }
  return out;
}

/**
 * Drop comments so prose about the rules (e.g. "never `listen()`") is not
 * flagged. Repeats until stable, so removing one comment can never splice
 * together a new opener such as `<!--` from the surrounding characters.
 */
function code(text: string): string {
  let prev = text;
  for (;;) {
    const next = stripCommentsOnce(prev);
    if (next === prev) return next;
    prev = next;
  }
}

describe("comment stripper", () => {
  it("removes block, HTML and line comments but keeps URLs", () => {
    expect(code("a /* x */ b <!-- y --> c // z\nd")).toBe("a  b  c \nd");
    expect(code('const u = "https://x.dev"; // note')).toBe('const u = "https://x.dev"; ');
  });

  it("reaches a fixed point when removal splices a new opener", () => {
    expect(code("<!<!---->-- listen() -->ok")).toBe("ok");
    // Block comments do not nest (C/TS semantics): the first `*/` closes.
    expect(code("/*/* a */b")).toBe("b");
  });

  it("treats an unterminated comment as running to the end", () => {
    expect(code("keep <!-- listen()")).toBe("keep ");
  });
});

describe("anti-leak architecture", () => {
  it("keeps test fixtures outside application imports", () => {
    const offenders = sources.filter((source) => /(?:from\s+|import\s*\(\s*)["'][^"']*(?:test\/fixtures|ipc\/demo-)/.test(code(source.text)));
    expect(offenders.map((source) => source.path)).toEqual([]);
  });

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
    const rows = sources.filter((s) =>
      /(OrcRow|VirtualStream|SubThreadView|InterventionCard|AgentMessageBubble|AgentMessageRow)\.svelte$/.test(s.path),
    );
    expect(rows.length).toBe(6);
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
