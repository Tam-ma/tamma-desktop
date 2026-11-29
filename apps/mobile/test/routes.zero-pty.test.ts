import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { describe, expect, it } from "vitest";

import { COMMAND_KINDS } from "../src/commands/kinds";
import { links, parseDeepLink, TABS } from "../src/navigation/routes";

const ROOT = resolve(import.meta.dirname, "..");

function sourceFiles(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    return statSync(p).isDirectory() ? sourceFiles(p) : /\.(ts|tsx)$/.test(name) ? [p] : [];
  });
}

describe("deep-link route matrix", () => {
  it.each([
    ["tamma://inbox", { tab: "inbox", decisionId: null }],
    ["tamma://decision/dec-review-r44", { tab: "inbox", decisionId: "dec-review-r44" }],
    ["tamma://orc", { tab: "orc", threadId: null, subThreadId: null }],
    ["tamma://orc/thread-retry", { tab: "orc", threadId: "thread-retry", subThreadId: null }],
    ["tamma://orc/thread-retry/sub/sub-deps", { tab: "orc", threadId: "thread-retry", subThreadId: "sub-deps" }],
    ["tamma://workflows", { tab: "workflows", workflowId: null, view: null, turnId: null }],
    ["tamma://workflow/wf-8f2", { tab: "workflows", workflowId: "wf-8f2", view: "detail", turnId: null }],
    ["tamma://workflow/wf-8f2/pr", { tab: "workflows", workflowId: "wf-8f2", view: "pr", turnId: null }],
    ["tamma://workflow/wf-8f2/diff/turn-7", { tab: "workflows", workflowId: "wf-8f2", view: "diff", turnId: "turn-7" }],
    ["tamma://quotas", { tab: "quotas", failoverId: null }],
    ["tamma://cost?failover=fo-1", { tab: "quotas", failoverId: "fo-1" }],
    ["tamma://settings", { tab: "settings", section: null }],
    ["tamma://settings/pairing", { tab: "settings", section: "pairing" }],
    ["tamma://settings/queue", { tab: "settings", section: "queue" }],
  ])("%s lands on the exact object", (url, route) => {
    expect(parseDeepLink(url)).toEqual(route);
  });

  it("link builders round-trip", () => {
    expect(parseDeepLink(links.turnDiff("wf-8f2", "turn-7"))).toMatchObject({ view: "diff", turnId: "turn-7" });
    expect(parseDeepLink(links.subThread("t", "s"))).toMatchObject({ subThreadId: "s" });
    expect(parseDeepLink(links.failover("fo-1"))).toMatchObject({ failoverId: "fo-1" });
  });

  it("rejects unknown, malformed and foreign links", () => {
    for (const bad of ["https://tamma.dev/inbox", "tamma://", "tamma://decision", "tamma://decision/a/b", "tamma://workflow/wf/zzz", "tamma://settings/root", "tamma://decision/<script>"]) {
      expect(parseDeepLink(bad)).toBeNull();
    }
  });
});

describe("zero raw PTY on mobile (owner decision)", () => {
  it("has exactly the five orc + governance surfaces — no terminal tab", () => {
    expect(TABS).toEqual(["inbox", "orc", "workflows", "quotas", "settings"]);
  });

  it("has no terminal / PTY / shell route or command", () => {
    for (const url of ["tamma://terminal", "tamma://pty", "tamma://workflow/wf-8f2/terminal", "tamma://shell"]) expect(parseDeepLink(url)).toBeNull();
    for (const kind of COMMAND_KINDS) expect(kind).not.toMatch(/pty|terminal|shell|stdin|keystroke|lease/i);
  });

  it("ships no terminal emulator dependency or PTY code path", () => {
    const pkg = JSON.parse(readFileSync(join(ROOT, "package.json"), "utf8")) as { dependencies: Record<string, string>; devDependencies: Record<string, string> };
    const deps = Object.keys({ ...pkg.dependencies, ...pkg.devDependencies });
    expect(deps.filter((d) => /xterm|pty|terminal/i.test(d))).toEqual([]);
    const offenders = [...sourceFiles(join(ROOT, "src")), join(ROOT, "App.tsx")].filter((file) => {
      const code = readFileSync(file, "utf8");
      return /from\s+["'][^"']*(xterm|node-pty|pty)[^"']*["']|["'](pty|terminal)\.[a-z]+["']/i.test(code);
    });
    expect(offenders).toEqual([]);
  });
});
