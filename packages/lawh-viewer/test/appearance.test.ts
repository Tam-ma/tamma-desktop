import { expect, it } from "vitest";
import { applyAppearance, ContentBridge, LANGS, MODES } from "../src/bridge.js";

it.each(MODES.flatMap(mode => LANGS.map(lang => [mode, lang] as const)))("applies %s and %s after the next navigation", (mode, lang) => {
  const attributes = new Map([["id", "page"]]);
  const root = {
    getAttribute: (k: string) => attributes.get(k) ?? null,
    setAttribute: (k: string, v: string) => { attributes.set(k, v); },
  };
  const bridge = new ContentBridge({
    frameWindow: {}, now: () => 0, lastActivation: () => null, onRequest: () => {},
    post: message => { expect(applyAppearance(root, message)).toBe(true); },
  });
  bridge.setAppearance(mode, lang);
  attributes.delete("dir");
  bridge.rebind();
  expect(Object.fromEntries(attributes)).toEqual({
    id: "page", "data-lawh-mode": mode, "data-lawh-lang": lang, dir: lang === "ar" ? "rtl" : "ltr",
  });
});
