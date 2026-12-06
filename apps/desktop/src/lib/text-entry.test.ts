/**
 * What a person types is sent as typed (benchmark defect: macOS smart quotes turned
 * `npm run "lint"` into `npm run “lint”` in the requirements answers and the composer).
 *
 * Every text field in the app spreads `plainText`, which turns off the web view's smart quotes,
 * smart dashes, spelling correction and automatic capitals. This scans every component, so a
 * new field without it fails here.
 */
import { cleanup, render, screen } from "@testing-library/svelte";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import Composer from "./components/canvas/Composer.svelte";
import { plainText } from "./text-entry";

const SRC = join(__dirname, "..");
/** Input types a person does not type text into. */
const NOT_TYPED = new Set(["checkbox", "radio", "range", "hidden", "file", "color", "button", "submit", "reset", "image"]);

function components(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) return components(p);
    return p.endsWith(".svelte") ? [p] : [];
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

interface Field {
  where: string;
  tag: string;
}

/** Every `<input>` and `<textarea>` a person types into, in every component. */
function textFields(): Field[] {
  return components(SRC).flatMap((file) => {
    const src = readFileSync(file, "utf8");
    const fields: Field[] = [];
    for (const m of src.matchAll(/<(input|textarea)\b/g)) {
      const tag = src.slice(m.index, tagEnd(src, m.index + m[0].length) + 1);
      const type = /\btype="([^"]*)"/.exec(tag)?.[1];
      if (type && NOT_TYPED.has(type)) continue;
      const line = src.slice(0, m.index).split("\n").length;
      fields.push({ where: `${relative(SRC, file)}:${line}`, tag });
    }
    return fields;
  });
}

describe("text fields send what is typed", () => {
  const fields = textFields();

  it("finds the fields of the defect, so the scan is not vacuous", () => {
    const where = fields.map((f) => f.where);
    expect(where.some((w) => w.startsWith("lib/components/canvas/Composer.svelte:"))).toBe(true);
    expect(where.filter((w) => w.startsWith("lib/components/canvas/RequirementsCard.svelte:"))).toHaveLength(3);
    expect(fields.length).toBeGreaterThan(60);
  });

  it("every input and textarea spreads plainText", () => {
    const missing = fields.filter((f) => !/\{\.\.\.plainText\}/.test(f.tag)).map((f) => f.where);
    expect(missing).toEqual([]);
  });

  it("plainText turns off spellcheck (WebKit's switch for smart quotes), autocorrect and autocapitalize", () => {
    expect(plainText).toEqual({ spellcheck: "false", autocorrect: "off", autocapitalize: "off" });
  });

  describe("rendered", () => {
    afterEach(cleanup);

    it("the composer carries the attributes in the DOM", () => {
      render(Composer);
      const box = screen.getByTestId("composer-input");
      expect(box).toHaveAttribute("spellcheck", "false");
      expect(box).toHaveAttribute("autocorrect", "off");
      expect(box).toHaveAttribute("autocapitalize", "off");
    });
  });
});
