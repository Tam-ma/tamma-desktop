import { describe, expect, it } from "vitest";

import { contentHeaders, contentSecurityPolicy, DESKTOP_FRAME_ANCESTORS, fetchDestAllowed, notFoundHeaders } from "../src/headers.js";
import { applyFrameAttributes, assertSandbox, frameAttributes } from "../src/sandbox.js";

describe("content headers", () => {
  it("emits the strict header set", () => {
    const h = contentHeaders({ frameAncestors: ["https://app.lawh.example"], mime: "text/html; charset=utf-8" });
    expect(h["x-content-type-options"]).toBe("nosniff");
    expect(h["referrer-policy"]).toBe("no-referrer");
    expect(h["cache-control"]).toBe("no-store");
    expect(h["vary"]).toBe("Sec-Fetch-Dest");
    const csp = h["content-security-policy"] ?? "";
    expect(csp).toContain("frame-ancestors https://app.lawh.example");
    expect(csp).toContain("connect-src 'none'");
    expect(csp).toContain("sandbox allow-scripts");
    expect(csp).not.toContain("allow-same-origin");
    expect(notFoundHeaders()["vary"]).toBe("Sec-Fetch-Dest");
  });

  it("refuses wildcard or non-https ancestors", () => {
    for (const bad of [[], ["*"], ["http://app.example"], ["https://*.example"], ["https://app.example/path"]]) {
      expect(() => contentSecurityPolicy(bad)).toThrow(RangeError);
    }
  });

  it("allows exactly the Tamma Desktop shell origins besides https app origins", () => {
    const csp = contentSecurityPolicy(["https://app.lawh.example", ...DESKTOP_FRAME_ANCESTORS]);
    expect(csp).toContain("frame-ancestors https://app.lawh.example tauri://localhost http://tauri.localhost https://tauri.localhost");
    for (const bad of [["tauri://evil"], ["http://tauri.localhost.evil"], ["tauri://localhost:1"], ["file://"]]) {
      expect(() => contentSecurityPolicy(bad)).toThrow(RangeError);
    }
  });

  it("gates on fetch metadata", () => {
    expect(fetchDestAllowed("iframe", true)).toBe(true);
    expect(fetchDestAllowed("document", true)).toBe(false);
    expect(fetchDestAllowed(null, true)).toBe(false);
    expect(fetchDestAllowed("image", true)).toBe(false);
    expect(fetchDestAllowed("image", false)).toBe(true);
    expect(fetchDestAllowed("document", false)).toBe(false);
    expect(fetchDestAllowed("iframe", false)).toBe(false);
    expect(fetchDestAllowed("object", false)).toBe(false);
  });
});

describe("sandbox frame", () => {
  it("uses allow-scripts + no-referrer and pins the content origin", () => {
    const a = frameAttributes("https://content.lawh.example/v/t/p/g/1/index.html", "https://content.lawh.example", "Page");
    expect(a.sandbox).toBe("allow-scripts");
    expect(a.referrerpolicy).toBe("no-referrer");
    expect(() => frameAttributes("https://evil.example/x", "https://content.lawh.example", "x")).toThrow(RangeError);
    expect(() => frameAttributes("https://u:p@content.lawh.example/x", "https://content.lawh.example", "x")).toThrow(RangeError);
  });

  it("sets sandbox before src and rejects widening", () => {
    const order: string[] = [];
    const attrs = new Map<string, string>();
    applyFrameAttributes(
      { setAttribute: (n, v) => (order.push(n), attrs.set(n, v)), getAttribute: (n) => attrs.get(n) ?? null },
      frameAttributes("https://c.example/v/t/p/g/1/index.html", "https://c.example", "t"),
    );
    expect(order[0]).toBe("sandbox");
    expect(order.at(-1)).toBe("src");
    for (const bad of ["allow-scripts allow-same-origin", "allow-same-origin", "allow-scripts allow-popups", "allow-scripts allow-top-navigation", ""]) {
      expect(() => assertSandbox(bad)).toThrow(RangeError);
    }
  });
});
