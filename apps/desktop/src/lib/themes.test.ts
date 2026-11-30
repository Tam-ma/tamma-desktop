/**
 * D5-6 theme gate: WCAG contrast of the Quiet Studio tokens in dark, light and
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
  const c = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((x) => (x <= 0.03928 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4));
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

  it.each(["dark", "light"] as const)("%s Quiet Studio meets AA for all text tokens and 3:1 for UI", (name) => {
    const t = THEMES[name];
    for (const [fg, bg] of [
      ["fg", "bg"],
      ["fg", "surface"],
      ["muted", "bg"],
      ["muted", "surface"],
      ["faint", "bg"],
      ["faint", "surface"],
      ["dim", "bg"],
      ["dim", "surface"],
      ["accent", "bg"],
      ["accent", "surface"],
      ["agent-msg", "bg"],
      ["agent-msg", "surface"],
      ["agent-msg", "agent-msg-surface"],
      ["fg", "agent-msg-surface"],
      ["muted", "agent-msg-surface"],
    ] as const) {
      expect(contrast(t[fg] ?? "", t[bg] ?? ""), `${name} ${fg}/${bg}`).toBeGreaterThanOrEqual(4.5);
    }
    for (const state of ["ok", "warn", "danger", "info", "steer", "agent-msg"] as const) {
      expect(contrast(t[state] ?? "", t["bg"] ?? ""), `${name} ${state}`).toBeGreaterThanOrEqual(4.5);
    }
    // Filled buttons: label on accent is held to the 3:1 UI-component bar (WCAG 1.4.11).
    expect(contrast(t["on-accent"] ?? "", t["accent"] ?? ""), `${name} on-accent`).toBeGreaterThanOrEqual(3);
    expect(contrast(t["on-steer"] ?? "", t["steer"] ?? ""), `${name} on-steer`).toBeGreaterThanOrEqual(3);
  });

  it("high-contrast mode meets AAA (7:1) for every text and state token", () => {
    const t = THEMES["high-contrast"];
    for (const k of ["fg", "muted", "faint", "accent", "accent-2", "steer", "agent-msg", "ok", "warn", "danger", "info"]) {
      expect(contrast(t[k] ?? "", t["bg"] ?? ""), k).toBeGreaterThanOrEqual(7);
    }
    for (const [fg, bg] of [
      ["agent-msg", "agent-msg-surface"],
      ["fg", "agent-msg-surface"],
      ["muted", "agent-msg-surface"],
      ["agent-msg-border", "bg"],
    ] as const) {
      expect(contrast(t[fg] ?? "", t[bg] ?? ""), `high-contrast ${fg}/${bg}`).toBeGreaterThanOrEqual(7);
    }
    expect(contrast(t["on-accent"] ?? "", t["accent"] ?? "")).toBeGreaterThanOrEqual(7);
    expect(contrast(t["on-steer"] ?? "", t["steer"] ?? "")).toBeGreaterThanOrEqual(7);
    expect(contrast(t["border-strong"] ?? "", t["bg"] ?? "")).toBeGreaterThanOrEqual(7);
  });

  it("honours prefers-reduced-motion globally", () => {
    expect(css).toMatch(/@media \(prefers-reduced-motion: reduce\)[\s\S]*transition-duration: 0\.01ms !important/);
  });
});
