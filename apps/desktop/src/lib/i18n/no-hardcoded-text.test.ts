// @vitest-environment node
/**
 * Translation lint: nothing a person reads may be written straight into a
 * component or module. It has to come from the catalog (`i18n.t(key)`), or
 * choosing Arabic leaves English on screen.
 *
 * The detector and its general allowlist (code, symbols, product names,
 * plumbing) are documented in `src/test/hardcoded-text.ts`. The few strings
 * that must stay exactly as written are listed below, each with its reason.
 */
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { findInSvelte, findInTs, isCodeLike, isPlumbing, isProse, isReadable } from "../../test/hardcoded-text";

const SRC = fileURLToPath(new URL("../..", import.meta.url));

/**
 * Strings that stay in the source on purpose. Each entry names the file, the
 * text (as the detector reports it) and why it is not a translation gap. An
 * entry that no longer matches anything fails the test, so the list cannot rot.
 */
const ALLOWED_TEXT: readonly { file: string; text: string | RegExp; why: string }[] = [
  { file: "lib/config/studio.ts", text: /^# Tamma Config Studio/, why: "A comment written into the generated configuration file, which is code." },
  { file: "lib/connectors/model.ts", text: /^> … · revision/, why: "A line of the document that is published to GitHub or Linear, in the document's own language." },
  { file: "lib/connectors/model.ts", text: /^<!-- /, why: "An HTML comment inside the published document; never drawn." },
  { file: "lib/lineage/model.ts", text: /^# Document lineage/, why: "The heading of the exported Markdown file, which is a document, not the interface." },
  { file: "lib/lineage/model.ts", text: /^- \*\* … \*\*/, why: "A row of the exported Markdown file." },
  { file: "lib/ipc/transport.ts", text: /^Tamma (?:lost its connection|refused an untrusted address):$/, why: "English prefixes sent by the native host; they are matched and cut off so the catalog text can replace them." },
  { file: "lib/components/dock/ThreadTreeInspector.svelte", text: "cancelled from desktop", why: "A reason recorded in the audit trail, not shown in the app." },
];

function walk(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}

const rel = (file: string): string => relative(SRC, file).split(sep).join("/");
/** Product source only: tests, fixtures and the catalogs themselves are not scanned. */
const scanned = (file: string): boolean => {
  const r = rel(file);
  return !r.startsWith("test/") && !r.includes("__tests__/") && !r.endsWith(".test.ts") && !r.endsWith(".d.ts") && !/^lib\/i18n\/catalog\./.test(r);
};
const allowed = (file: string, text: string): number => ALLOWED_TEXT.findIndex((a) => a.file === file && (typeof a.text === "string" ? a.text === text : a.text.test(text)));

describe("the hard-coded text detector", () => {
  it("reports text nodes, readable attributes and rendered strings in a component", () => {
    const found = findInSvelte(`<script lang="ts">
      import { i18n } from "../i18n/i18n.svelte";
      let { busy, count }: { busy: boolean; count: number } = $props();
      const TABS = [{ id: "usage", label: "Usage" }];
      const STATE_LABELS = { active: "Active", idle: i18n.t("project.status.idle") };
      const note = \`Checked \${count} minutes ago\`;
    </script>
    <h2>Model breakdown</h2>
    <p>{count} provider{count === 1 ? "" : "s"} active</p>
    <button aria-label="Close model details" title={busy ? "Saving…" : "Save changes"}>{busy ? "Saving…" : i18n.t("common.save")}</button>
    <input placeholder="Filter models…" />
    <Toggle label="Allow messages" hint={i18n.t("x")} />
    {@render heading("General")}`).map((f) => f.text);
    for (const text of ["Usage", "Active", "Checked … minutes ago", "Model breakdown", "provider", "active", "Close model details", "Saving…", "Save changes", "Filter models…", "Allow messages", "General"]) {
      expect(found, text).toContain(text);
    }
  });

  it("accepts catalog lookups, code, symbols, names and plumbing", () => {
    const found = findInSvelte(`<script lang="ts">
      import { daemon } from "../stores/daemon.svelte";
      import { i18n } from "../i18n/i18n.svelte";
      let { tone, pct }: { tone: string; pct: number } = $props();
      const cls = tone === "ok" ? "border-ok/40 bg-ok/10 text-ok" : "text-muted hover:bg-hover";
      const KEYS: Record<string, string> = { active: "switcher.state.active" };
      const PROVIDER_LABEL = { claude: "Claude", codex: "Codex / Astra" };
      void daemon.request("daemon_call", { op: { op: "thread_cancel", reason: "cancelled by the test" } });
      console.warn("something odd happened here");
    </script>
    <section class="card p-4 {cls}" aria-label={i18n.t("usage.tokens")} data-testid="kpi-tokens">
      <h3>{i18n.t("usage.tokens")}</h3>
      <span>{pct === null ? "—" : i18n.percent(pct)}</span> · <kbd>Esc</kbd> <code>tamma attach</code>
      <span style:width="{pct}%" style:transform="scale({pct}) translate(0, 4px)">Claude Code</span>
      <input placeholder="#2563eb" /><input placeholder="localhost:5173" /><input placeholder="path/to/file.ts" />
      <p>{i18n.t("agentMessage.sentTo")} <button title={i18n.t("x", { a: "b" })}>{tone}</button> →</p>
    </section>`);
    expect(found).toEqual([]);
  });

  it("reports sentences, shown fields and label maps in a module", () => {
    const found = findInTs(`
      import type { MessageKey } from "./i18n.svelte";
      export const LAYER_LABEL = { builtin: "Built-in", repo: "Repo" };
      export const SHORTCUT_TITLES: Record<string, MessageKey> = { openPalette: "shortcut.openPalette" };
      export function check(n: number): { message: string } | null {
        if (n === 0) throw new Error("developer invariant: n is never zero here");
        return n > 3 ? { message: "Required approvals must be from 0 to 3" } : null;
      }
      export const PRESET = { id: "full-auto", label: "Full auto", icon: "sparkles", cls: "text-ok font-medium" };
    `).map((f) => f.text);
    expect(found.sort()).toEqual(["Built-in", "Full auto", "Repo", "Required approvals must be from 0 to 3"]);
  });

  it("tells words from code", () => {
    expect(isProse("kept separate from the subscription bill")).toBe(true);
    expect(isProse("flex items-center gap-2 text-xs")).toBe(false);
    expect(isProse("usage.tokens.input")).toBe(false);
    expect(isProse("العربية")).toBe(true);
    expect(isPlumbing("button, [href], input:not([disabled])")).toBe(true);
    expect(isCodeLike("localhost:5173")).toBe(true);
    expect(isCodeLike("Sign-in")).toBe(false);
    expect(isReadable("Claude Code")).toBe(false);
    expect(isReadable("Claude Code sign-in terminal")).toBe(true);
  });
});

describe("no hard-coded text in what people read", () => {
  const files = walk(SRC).filter(scanned);
  const components = files.filter((f) => f.endsWith(".svelte"));
  const modules = files.filter((f) => f.endsWith(".ts"));
  const used = new Set<number>();

  const offenders = (list: string[], find: (source: string) => { line: number; kind: string; text: string }[]): string[] =>
    list.flatMap((file) => {
      const name = rel(file);
      return find(readFileSync(file, "utf8")).flatMap((f) => {
        const hit = allowed(name, f.text);
        if (hit >= 0) {
          used.add(hit);
          return [];
        }
        return [`${name}:${f.line} [${f.kind}] ${f.text.slice(0, 120)}`];
      });
    });

  it("components", () => {
    expect(components.length).toBeGreaterThan(60);
    expect(offenders(components, findInSvelte)).toEqual([]);
  });

  it("modules (label maps, notices, validation and error text)", () => {
    expect(modules.length).toBeGreaterThan(40);
    expect(offenders(modules, findInTs)).toEqual([]);
  });

  it("every allowlist entry is still needed", () => {
    offenders(components, findInSvelte);
    offenders(modules, findInTs);
    const stale = ALLOWED_TEXT.filter((_, i) => !used.has(i)).map((a) => `${a.file}: ${String(a.text)}`);
    expect(stale).toEqual([]);
  });
});
