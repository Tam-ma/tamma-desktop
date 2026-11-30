/**
 * Theme gate: WCAG contrast of the visual-system tokens
 * (docs/design/DESKTOP-VISUAL-SYSTEM.md section 3) in dark, light and
 * high-contrast modes, computed straight from `app.css` so a token edit that
 * breaks legibility fails CI.
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

// Vitest runs with the package root as cwd; read the source, not Tailwind's transform.
const css = readFileSync(resolve(process.cwd(), "src/app.css"), "utf8");

function block(selector: string): Record<string, string> {
  const start = css.indexOf(selector);
  expect(start, selector).toBeGreaterThanOrEqual(0);
  const open = css.indexOf("{", start);
  const close = css.indexOf("}", open);
  const out: Record<string, string> = {};
  for (const m of css.slice(open, close).matchAll(/--color-([\w-]+):\s*(#[0-9a-fA-F]{6})/g)) {
    if (m[1] && m[2]) out[m[1]] = m[2];
  }
  return out;
}

function luminance(hex: string): number {
  const c = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((x) => (x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4));
  return 0.2126 * (c[0] ?? 0) + 0.7152 * (c[1] ?? 0) + 0.0722 * (c[2] ?? 0);
}

export function contrast(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return ((hi ?? 0) + 0.05) / ((lo ?? 0) + 0.05);
}

const THEMES = {
  dark: block("@theme {"),
  light: block(':root[data-theme="light"] {'),
  "high-contrast": block(':root[data-theme="high-contrast"] {'),
};

describe("theme contrast gates", () => {
  it("computes WCAG ratios correctly", () => {
    expect(contrast("#000000", "#ffffff")).toBeCloseTo(21, 5);
    expect(contrast("#777777", "#777777")).toBeCloseTo(1, 5);
  });

  it.each(["dark", "light"] as const)("%s meets AA for all text tokens and 3:1 for control edges", (name) => {
    const t = THEMES[name];
    for (const bg of ["chrome", "bg", "surface", "surface-2", "raised", "pop", "hover", "active"]) {
      for (const fg of ["fg", "muted", "faint", "dim", "accent", "accent-2", "ok", "warn", "danger", "info", "steer", "border", "border-strong", "meter"]) {
        const minimum = fg.startsWith("border") || fg === "meter" ? 3 : 4.5;
        expect(contrast(t[fg]!, t[bg]!), `${name} ${fg}/${bg}`).toBeGreaterThanOrEqual(minimum);
      }
    }
    for (const [fg, bg] of [["on-accent", "accent"], ["on-accent", "accent-2"], ["on-accent", "danger"], ["on-steer", "steer"]] as const) {
      expect(contrast(t[fg]!, t[bg]!), `${name} ${fg}/${bg}`).toBeGreaterThanOrEqual(4.5);
    }
    for (const [fg, bg, minimum] of [
      ["agent-msg", "bg", 4.5],
      ["agent-msg", "surface", 4.5],
      ["agent-msg", "agent-msg-surface", 4.5],
      ["fg", "agent-msg-surface", 4.5],
      ["muted", "agent-msg-surface", 4.5],
      ["agent-msg-border", "agent-msg-surface", 3],
      ["agent-msg-border", "bg", 3],
      ["sas-fg", "sas-surface", 4.5],
      ["muted", "sas-surface", 4.5],
      ["sas-border", "sas-surface", 3],
      ["sas-border", "bg", 3],
      ["sas-border", "surface", 3],
    ] as const) {
      expect(contrast(t[fg]!, t[bg]!), `${name} ${fg}/${bg}`).toBeGreaterThanOrEqual(minimum);
    }
    expect(css).toContain("outline: 2px solid var(--color-accent)");
  });

  it.each(["dark", "light"] as const)("%s message bubble keeps every text tone readable", (name) => {
    const t = THEMES[name];
    for (const fg of ["fg", "muted", "faint", "dim", "accent", "accent-2", "ok", "warn", "danger", "info", "steer"]) {
      expect(contrast(t[fg]!, t["bubble"]!), `${name} ${fg}/bubble`).toBeGreaterThanOrEqual(4.5);
    }
    // A control edge drawn on the bubble still has to be identifiable.
    expect(contrast(t["border"]!, t["bubble"]!), `${name} border/bubble`).toBeGreaterThanOrEqual(3);
  });

  it.each(["dark", "light", "high-contrast"] as const)("%s window close button is legible on hover and focus", (name) => {
    const t = THEMES[name];
    const required = name === "high-contrast" ? 7 : 4.5;
    expect(contrast(t["on-close"]!, t["close"]!), `${name} on-close/close`).toBeGreaterThanOrEqual(required);
    // The focus ring on the close button must show against both the bar and the red fill.
    for (const bg of ["chrome", "bg"]) {
      expect(contrast(t["accent"]!, t[bg]!), `${name} focus ring on ${bg}`).toBeGreaterThanOrEqual(3);
    }
  });

  it.each(["dark", "light"] as const)("%s hairline is visible but stays decorative", (name) => {
    const t = THEMES[name];
    for (const bg of ["chrome", "bg", "surface", "surface-2", "pop", "bubble"]) {
      const ratio = contrast(t["line"]!, t[bg]!);
      // Visible against every surface it separates...
      expect(ratio, `${name} line/${bg}`).toBeGreaterThanOrEqual(1.15);
      // ...and clearly quieter than the control edge, so the two never get confused.
      expect(ratio, `${name} line/${bg} quieter than border`).toBeLessThan(contrast(t["border"]!, t[bg]!));
    }
  });

  it.each(["dark", "light"] as const)("%s surfaces step in tone so regions separate without outlines", (name) => {
    const t = THEMES[name];
    for (const [a, b] of [["chrome", "bg"], ["bg", "surface"], ["hover", "active"], ["bg", "bubble"], ["surface", "raised"]] as const) {
      expect(contrast(t[a]!, t[b]!), `${name} ${a} vs ${b}`).toBeGreaterThan(1.03);
    }
  });

  it("uses the same tokens for explicit light and system light", () => {
    expect(block(":root:not([data-theme]) {")).toEqual(THEMES.light);
  });

  it.each(["dark", "light"] as const)("%s status labels remain readable on tinted controls", (name) => {
    const t = THEMES[name];
    for (const tone of ["steer", "ok", "warn", "danger", "info", "accent"]) {
      const opacity = tone === "steer" ? 0.25 : 0.15;
      for (const surface of ["bg", "surface", "surface-2", "raised", "bubble"]) {
        const channels = [1, 3, 5].map((i) => {
          const ink = parseInt(t[tone]!.slice(i, i + 2), 16);
          const base = parseInt(t[surface]!.slice(i, i + 2), 16);
          return Math.round(ink * opacity + base * (1 - opacity)).toString(16).padStart(2, "0");
        });
        expect(contrast(t[tone]!, "#" + channels.join("")), `${name} ${tone} on tinted ${surface}`).toBeGreaterThanOrEqual(4.5);
      }
    }
  });

  it("high-contrast mode meets AAA (7:1) for every text and state token", () => {
    const t = THEMES["high-contrast"];
    for (const k of ["fg", "muted", "faint", "dim", "accent", "accent-2", "steer", "agent-msg", "ok", "warn", "danger", "info"]) {
      for (const bg of ["chrome", "bg", "surface", "surface-2", "raised", "pop", "bubble"]) {
        expect(contrast(t[k] ?? "", t[bg] ?? ""), `high-contrast ${k}/${bg}`).toBeGreaterThanOrEqual(7);
      }
    }
    // Hairlines turn into solid, identifiable lines in this theme.
    for (const k of ["line", "border"]) {
      expect(contrast(t[k] ?? "", t["bg"] ?? ""), `high-contrast ${k}`).toBeGreaterThanOrEqual(4.5);
    }
    for (const [fg, bg] of [
      ["agent-msg", "agent-msg-surface"],
      ["fg", "agent-msg-surface"],
      ["muted", "agent-msg-surface"],
      ["agent-msg-border", "bg"],
      ["sas-fg", "sas-surface"],
      ["muted", "sas-surface"],
      ["sas-border", "sas-surface"],
      ["sas-border", "bg"],
    ] as const) {
      expect(contrast(t[fg] ?? "", t[bg] ?? ""), `high-contrast ${fg}/${bg}`).toBeGreaterThanOrEqual(7);
    }
    expect(contrast(t["on-accent"] ?? "", t["accent"] ?? "")).toBeGreaterThanOrEqual(7);
    expect(contrast(t["on-steer"] ?? "", t["steer"] ?? "")).toBeGreaterThanOrEqual(7);
    expect(contrast(t["border-strong"] ?? "", t["bg"] ?? "")).toBeGreaterThanOrEqual(7);
  });

  it("defines every colour token in all three themes", () => {
    const names = Object.keys(THEMES.dark).sort();
    expect(Object.keys(THEMES.light).sort()).toEqual(names);
    // High contrast declares hover/active as translucent white, not hex.
    expect(Object.keys(THEMES["high-contrast"]).sort()).toEqual(names.filter((n) => n !== "hover" && n !== "active"));
    for (const added of ["line", "bubble", "close", "on-close"]) expect(names).toContain(added);
  });

  it("exposes the scale tokens components rely on", () => {
    for (const token of ["--text-2xs", "--text-prose", "--radius-control", "--radius-card", "--radius-bubble", "--radius-composer", "--shadow-pop", "--shadow-composer", "--ease-quiet", "--duration-fast", "--duration-base", "--titlebar-height", "--traffic-light-inset"]) {
      expect(css, token).toContain(`${token}:`);
    }
  });

  it("honours prefers-reduced-motion globally", () => {
    expect(css).toMatch(/@media \(prefers-reduced-motion: reduce\)[\s\S]*transition-duration: 0\.01ms !important/);
  });
});
