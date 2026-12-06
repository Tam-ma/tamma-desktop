/**
 * What a person types is sent as typed (benchmark defect: macOS smart quotes turned
 * `npm run "lint"` into `npm run “lint”` in the requirements answers and the composer).
 *
 * Every text field in the app spreads `plainText`, which turns off the web view's smart quotes,
 * smart dashes, spelling correction and automatic capitals. This scans every source file for
 * every way to make one, so a new field without it fails here:
 * - `<input>` / `<textarea>` (and `<svelte:element this="input">`), except non-text input types;
 * - a component's text input, such as bits-ui's `<Command.Input>`;
 * - an editable region (`contenteditable`);
 * - a field made in code (`document.createElement("input")`), whose file must apply `plainText`.
 */
import { cleanup, render, screen } from "@testing-library/svelte";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import Composer from "./components/canvas/Composer.svelte";
import CommandPalette from "./components/shell/CommandPalette.svelte";
import { ui } from "./stores/ui.svelte";
import { plainText } from "./text-entry";

const SRC = join(__dirname, "..");
/** Input types a person does not type text into. */
const NOT_TYPED = new Set(["checkbox", "radio", "range", "hidden", "file", "color", "button", "submit", "reset", "image"]);
const SPREADS = /\{\.\.\.plainText\}/;

/** The app's source files: components and modules, not tests or the test helpers in `src/test`. */
function sources(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) return p === join(SRC, "test") ? [] : sources(p);
    return /\.(svelte|ts)$/.test(p) && !/\.test\.ts$/.test(p) ? [p] : [];
  });
}

/** Where the tag that starts at `from` ends: its `>`, outside quotes and `{…}` expressions (or the file's end). */
function tagEnd(src: string, from: number): number {
  let depth = 0;
  let quote: string | null = null;
  for (let i = from; i < src.length; i++) {
    const c = src[i]!;
    if (quote) {
      if (c === quote) quote = null;
    } else if (depth === 0 && (c === '"' || c === "'")) quote = c;
    else if (c === "{") depth++;
    else if (c === "}") depth--;
    else if (c === ">" && depth === 0) return i;
  }
  return src.length;
}

/** A field a person types into: its line and whether it spreads `plainText`. */
interface Field {
  line: number;
  plain: boolean;
}

/** Every text field a component's markup makes. */
function markupFields(src: string): Field[] {
  const fields: Field[] = [];
  const opener =
    /<(?:(input|textarea)\b|svelte:element\b(?=[^>]*\bthis=\{?["'](?:input|textarea)["'])|[A-Z][A-Za-z0-9]*\.(?:Input|Textarea)\b)/g;
  // HTML attribute names ignore case: `contentEditable` makes an editable region too.
  const editable = /\bcontenteditable\b/gi;
  for (const m of [...src.matchAll(opener), ...src.matchAll(editable)]) {
    let start = m.index;
    if (m[0].toLowerCase() === "contenteditable") {
      // The attribute's own tag: from its `<` to its `>`.
      start = src.lastIndexOf("<", m.index);
      const value = /^contenteditable\s*=\s*["']?(\w+)/i.exec(src.slice(m.index))?.[1];
      if (value?.toLowerCase() === "false") continue;
    }
    const tag = src.slice(start, tagEnd(src, start + 1) + 1);
    const type = /\btype="([^"]*)"/.exec(tag)?.[1];
    if (m[1] && type && NOT_TYPED.has(type)) continue;
    fields.push({ line: src.slice(0, start).split("\n").length, plain: SPREADS.test(tag) });
  }
  return fields;
}

/** Text fields made in code: each file that makes one must apply `plainText` to it. */
function codeFields(src: string): Field[] {
  return [...src.matchAll(/createElement\(\s*["'`](?:input|textarea)["'`]/g)].map((m) => ({
    line: src.slice(0, m.index).split("\n").length,
    plain: /\bplainText\b/.test(src),
  }));
}

function fieldsIn(src: string): Field[] {
  return [...markupFields(src), ...codeFields(src)];
}

describe("text fields send what is typed", () => {
  const files = sources(SRC).map((file) => ({ where: relative(SRC, file), src: readFileSync(file, "utf8") }));
  const fields = files.flatMap(({ where, src }) => fieldsIn(src).map((f) => ({ ...f, where: `${where}:${f.line}` })));

  it("finds the fields of the defect, so the scan is not vacuous", () => {
    const where = fields.map((f) => f.where);
    expect(where.some((w) => w.startsWith("lib/components/canvas/Composer.svelte:"))).toBe(true);
    expect(where.filter((w) => w.startsWith("lib/components/canvas/RequirementsCard.svelte:"))).toHaveLength(3);
    expect(where.some((w) => w.startsWith("lib/components/shell/CommandPalette.svelte:"))).toBe(true);
    expect(fields.length).toBeGreaterThan(70);
  });

  it("every text field spreads plainText", () => {
    expect(fields.filter((f) => !f.plain).map((f) => f.where)).toEqual([]);
  });

  it("the scan reports each kind of field that lacks plainText", () => {
    const missing = (src: string) => fieldsIn(src).filter((f) => !f.plain).length;
    expect(missing('<input class="field" bind:value={v} />')).toBe(1);
    expect(missing('<input\n  type="text"\n  value={x > 1 ? "a" : "b"}\n/>')).toBe(1);
    expect(missing("<textarea></textarea>")).toBe(1);
    expect(missing('<svelte:element this="textarea" />')).toBe(1);
    expect(missing('<Command.Input placeholder="Search" />')).toBe(1);
    expect(missing('<div contenteditable="true" role="textbox"></div>')).toBe(1);
    expect(missing("<p contenteditable>x</p>")).toBe(1);
    expect(missing('<div contentEditable="true"></div>')).toBe(1);
    expect(missing("<pre CONTENTEDITABLE>x</pre>")).toBe(1);
    expect(missing('const box = document.createElement("textarea");')).toBe(1);
    // Fields that are fine, or that a person does not type into.
    expect(missing('<input {...plainText} type="search" />')).toBe(0);
    expect(missing('<Command.Input {...plainText} class="h-11" />')).toBe(0);
    expect(missing('<input type="checkbox" bind:checked={on} />')).toBe(0);
    expect(missing('<div contenteditable="false"></div>')).toBe(0);
    expect(missing('<div contentEditable="FALSE"></div>')).toBe(0);
    expect(missing('<div contentEditable="true" {...plainText}></div>')).toBe(0);
    expect(missing('import { plainText } from "./text-entry";\nObject.assign(document.createElement("input"), plainText);')).toBe(0);
  });

  it("plainText turns off spellcheck (WebKit's switch for smart quotes), autocorrect and autocapitalize", () => {
    expect(plainText).toEqual({ spellcheck: "false", autocorrect: "off", autocapitalize: "off" });
  });

  describe("rendered", () => {
    afterEach(() => {
      cleanup();
      ui.paletteOpen = false;
    });

    function expectPlain(field: HTMLElement): void {
      expect(field).toHaveAttribute("spellcheck", "false");
      expect(field).toHaveAttribute("autocorrect", "off");
      expect(field).toHaveAttribute("autocapitalize", "off");
    }

    it("the composer carries the attributes in the DOM", () => {
      render(Composer);
      expectPlain(screen.getByTestId("composer-input"));
    });

    it("the command palette's search field carries them through the bits-ui component", () => {
      ui.paletteOpen = true;
      render(CommandPalette);
      expectPlain(screen.getByPlaceholderText("Type a command, project or setting…"));
    });
  });
});
