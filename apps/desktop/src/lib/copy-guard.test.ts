// @vitest-environment node
/**
 * Wording guard (docs/design/DESKTOP-VISUAL-SYSTEM.md, principle 7): internal
 * names must not reach the people using the app, in English or Arabic.
 *
 * It scans what is shown, not how the code is written: the values of both
 * catalogues, and the text, labels and sentence-like strings of every
 * component. Keys, ids, imports, identifiers and comments are free to use the
 * internal names.
 */
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { ar } from "./i18n/catalog.ar";
import { en } from "./i18n/catalog.en";

const SRC = fileURLToPath(new URL("..", import.meta.url));

/** Names of internal parts. The thing people talk to is "Tamma"; the optional cloud feature is "Tamma AI". */
const BANNED = /acpRegistry:|tammad|daemon|orchestrat|brain|tammaai|lawh|saqr|\bpool(?:ed|ing|s)?\b|fail ?over|rotation/i;
/** The same names as they were rendered in Arabic. `لوح` is allowed inside `لوحة` (panel, keyboard). */
const BANNED_AR = /لوح(?!ة)|صقر|منسّق|منسق|عقل|الخادم|محرّك|محرك/;

/**
 * Text that may keep a banned word: literal commands people type, names of other products, and
 * the name of the Roles card for the agent people talk to (`roles.orchestrator`), which the owner chose
 * to be "Orchestrator" so the card says what it is. Only that exact label is allowed.
 */
const ALLOWED: readonly RegExp[] = [/^\s*Orchestrator\s*$/, /^\s*المنسّق\s*$/];

const offends = (text: string, arabic = false): boolean => {
  // `{expr}` in markup is code (e.g. {lastFailover.to}), not text people read.
  const cleaned = ALLOWED.reduce((s, allow) => s.replace(allow, " "), text.replace(/\{[^{}]*\}/g, " "));
  return BANNED.test(cleaned) || (arabic && BANNED_AR.test(cleaned));
};

function walk(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}

/** Attributes and object fields whose value is always shown or read out, even when it is one word. */
const SHOWN_FIELDS = "title|subtitle|label|short|aria-label|placeholder|alt|hint|blurb|summary|heading|caption|message|description|detail|text|name";

/** Everything in a component that a person can see or hear. */
export function shownText(source: string): string[] {
  let s = source
    .replace(/<!--[\s\S]*?-->/g, " ")
    .replace(/\/\*[\s\S]*?\*\//g, " ")
    .replace(/(^|[^:"'`])\/\/[^\n]*/g, "$1 ");
  // Imports and test ids are plumbing.
  s = s.replace(/^\s*import\s[^;]*;?\s*$/gm, " ").replace(/data-testid=(?:"[^"]*"|\{[^}]*\})/g, " ");
  // Class lists are styling, including the expressions inside them.
  s = s.replace(/\bclass=(?:"[^"]*"|'[^']*')/g, " ");
  const out: string[] = [];

  // 1. One-word values of fields that are always shown: label: "Lawh", aria-label="Lawh".
  for (const m of s.matchAll(new RegExp(`(?:^|[\\s{,(<])(?:${SHOWN_FIELDS})\\s*[:=]\\s*(?:"([^"\\n]*)"|'([^'\\n]*)'|\`([^\`\\n]*)\`)`, "g"))) {
    out.push(m[1] ?? m[2] ?? m[3] ?? "");
  }
  // 2. Sentence-like strings anywhere (a single-line literal with a space once interpolations are removed).
  for (const m of s.matchAll(/"((?:[^"\\\n]|\\.)*)"|'((?:[^'\\\n]|\\.)*)'|`((?:[^`\\\n]|\\.)*)`/g)) {
    const raw = (m[1] ?? m[2] ?? m[3] ?? "").replace(/\$\{[^}]*\}/g, " ");
    if (/\S\s+\S/.test(raw)) out.push(raw);
  }
  // 3. Text between tags, with `{expressions}` removed.
  const markup = s.replace(/<script\b[\s\S]*?<\/script\b[^>]*>/gi, " ").replace(/<style\b[\s\S]*?<\/style\b[^>]*>/gi, " ");
  let depth = 0;
  let flat = "";
  for (const ch of markup) {
    if (ch === "{") depth += 1;
    else if (ch === "}") depth = Math.max(0, depth - 1);
    else if (depth === 0) flat += ch;
    if (ch === "{" && depth === 1) flat += " ";
  }
  for (const m of flat.matchAll(/>([^<>]+)</g)) {
    const text = (m[1] ?? "").trim();
    if (/[A-Za-z\u0600-\u06FF]{2,}/.test(text)) out.push(text);
  }
  return out;
}

describe("the text extractor", () => {
  it("sees text nodes, shown attributes and sentence strings", () => {
    const found = shownText(`<script lang="ts">
      import { daemon } from "../stores/daemon.svelte";
      const TABS = [{ id: "lawh", label: "Lawh Decisions", short: "Lawh" }];
      const note = \`Connected to \${daemon.state.live} over the daemon socket\`;
    </script>
    <!-- the daemon comment -->
    <p class="text-muted" data-testid="lawh-empty">No Lawh decision {count} is waiting.</p>
    <button aria-label="Saqr" onclick={() => daemon.request("daemon_call", {})}>{i18n.t("x")}</button>`);
    expect(found).toContain("Lawh Decisions");
    expect(found).toContain("Lawh");
    expect(found).toContain("Saqr");
    expect(found.some((t) => t.includes("No Lawh decision") && t.includes("is waiting."))).toBe(true);
    expect(found.some((t) => t.includes("over the daemon socket"))).toBe(true);
  });

  it("ignores imports, comments, ids, test ids, class lists and identifiers", () => {
    const found = shownText(`<script lang="ts">
      import { daemon } from "../stores/daemon.svelte";
      import LawhFrame from "../lawh/LawhFrame.svelte";
      // the orchestrator is internal
      const view = ui.view === "orc" ? null : "lawh";
      void daemon.request("daemon_call", { op: { op: "saqr_list" } });
    </script>
    <div class="flex bg-agent-msg-surface gap-2" data-testid="lawh-frame" data-kind="lawh">{daemon.state.brain}</div>`);
    expect(found.filter((t) => offends(t))).toEqual([]);
  });
});

describe("no internal names in what people read", () => {
  it.each([
    ["English", en, false],
    ["Arabic", ar, true],
  ] as const)("%s catalogue", (_name, catalog, arabic) => {
    const offenders = Object.entries(catalog)
      .filter(([, value]) => offends(String(value).replace(/\{[a-zA-Z]+\}/g, " "), arabic))
      .map(([key, value]) => `${key}: ${value}`);
    expect(offenders).toEqual([]);
  });

  it("describes Tamma AI accounts in terms of plans", () => {
    for (const [key, message] of Object.entries(en)) {
      if (key.startsWith("tammaAi.")) expect(message, key).not.toMatch(/\bseats?\b/i);
    }
  });

  it("components", () => {
    const files = walk(SRC).filter((p) => p.endsWith(".svelte") && !p.includes(`${sep}test${sep}`));
    expect(files.length).toBeGreaterThan(60);
    const offenders = files.flatMap((file) =>
      shownText(readFileSync(file, "utf8"))
        .filter((text) => offends(text, true))
        .map((text) => `${relative(SRC, file).split(sep).join("/")}: ${text.replace(/\s+/g, " ").slice(0, 120)}`),
    );
    expect([...new Set(offenders)]).toEqual([]);
  });

  it("the built-in action levels Tamma sends to Settings and the dial", () => {
    // Shown in Settings → Automation → Autonomy, the status-bar dial and the welcome screen.
    const file = fileURLToPath(new URL("../../../../crates/tamma-workflows/src/governance_labels.rs", import.meta.url));
    const labels = [...readFileSync(file, "utf8").matchAll(/=>\s*\{?\s*"([^"]+)"/g)].map((m) => m[1]!);
    expect(labels.length).toBeGreaterThan(60);
    const jargon = /coarse|\bmcp\b|projection|dispatch|ingest|override|\bdial\b|forge|[a-z]+:[a-z]/i;
    expect(labels.filter((text) => offends(text) || jargon.test(text))).toEqual([]);
  });

  it("always writes the cloud feature as two words", () => {
    for (const [key, value] of [...Object.entries(en), ...Object.entries(ar)]) {
      expect(String(value), key).not.toMatch(/TammaAI|Tamma-AI/);
    }
  });
});
