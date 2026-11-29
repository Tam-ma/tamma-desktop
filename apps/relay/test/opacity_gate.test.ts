/**
 * AC2 — opaque forwarding only: the static forbidden-API gate passes on
 * `src/`, and planted canaries prove the gate actually bites.
 */
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

import { ENDPOINT_ONLY, FILE_ALLOWLIST, SAQR_RELAY_SRC_DIR, scanDirectory, scanSource } from "../scripts/opacity-gate.js";

describe("AC2 static opacity gate", () => {
  it("src/ has zero decrypt APIs, crypto imports, payload decoding, content access or console logging", () => {
    const { files, violations } = scanDirectory();
    expect(files.length).toBeGreaterThanOrEqual(10);
    expect(files).toContain("host-do.ts");
    // The extracted Saqr packages are scanned too (relay-reachable protocol modules).
    expect(files).toEqual(expect.arrayContaining(["envelope.ts", "dpop.ts", "protocol.ts", "queue.ts", "sas.ts"]));
    for (const endpointOnly of ENDPOINT_ONLY) expect(files).not.toContain(endpointOnly);
    expect(violations).toEqual([]);
  });

  it("every file-scoped allow-list entry carries a written justification", () => {
    for (const [file, rules] of Object.entries(FILE_ALLOWLIST)) {
      for (const [rule, why] of Object.entries(rules)) {
        expect(why, `${file}:${rule}`).toMatch(/.{30,}/);
      }
    }
  });

  it("planted canaries fail the gate", () => {
    const canaries: { source: string; rule: string }[] = [
      { source: `import sodium from "libsodium-wrappers";`, rule: "crypto-import" },
      { source: `import { createDecipheriv } from "node:crypto";`, rule: "crypto-import" },
      { source: `const { chacha20poly1305 } = await import("@noble/ciphers/chacha");`, rule: "crypto-import" },
      { source: `const x = require("tweetnacl");`, rule: "crypto-import" },
      { source: `import { openEnvelope } from "@tamma/saqr-protocol/sealed";`, rule: "crypto-import" },
      { source: `await crypto.subtle.decrypt({ name: "AES-GCM", iv }, key, data);`, rule: "decrypt-api" },
      { source: `const key = await crypto.subtle.unwrapKey("raw", w, k, a, b, true, []);`, rule: "decrypt-api" },
      { source: `const bits = await crypto.subtle.deriveBits(params, priv, 256);`, rule: "decrypt-api" },
      { source: `const plain = secretbox_open(box, nonce, key);`, rule: "decrypt-api" },
      { source: `const text = new TextDecoder().decode(frame);`, rule: "payload-decode" },
      { source: `forward(envelope.ciphertext);`, rule: "ciphertext-access" },
      { source: `const prompt = frame.payload;`, rule: "ciphertext-access" },
      { source: `console.log("frame", frame);`, rule: "console" },
    ];
    for (const { source, rule } of canaries) {
      const violations = scanSource("host-do.ts", source);
      expect(violations.map((v) => v.rule), source).toContain(rule);
    }
  });

  it("prose in comments and strings is not a violation; inline waivers need a justification", () => {
    expect(scanSource("host-do.ts", `// the relay never decrypts anything\nconst s = "cannot decrypt";`)).toEqual([]);
    expect(scanSource("host-do.ts", `/* decrypt\n console.log */ const ok = 1;`)).toEqual([]);
    const unjustified = `// opacity-allow(console): ok\nconsole.log(1);`;
    expect(scanSource("host-do.ts", unjustified).map((v) => v.rule)).toEqual(["console"]);
    const justified = `// opacity-allow(console): bootstrapping diagnostics sink only\nconsole.log(1);`;
    expect(scanSource("host-do.ts", justified)).toEqual([]);
  });

  it("the file allow-list is file-scoped: envelope.ts may decode its header, host-do.ts may not", () => {
    const decode = `const header = new TextDecoder().decode(view);`;
    expect(scanSource("envelope.ts", decode)).toEqual([]);
    expect(scanSource("host-do.ts", decode)).toHaveLength(1);
  });

  it("the relay never imports a decryption-capable module anywhere in src/", () => {
    const worker = readFileSync(join(SAQR_RELAY_SRC_DIR, "worker.ts"), "utf8");
    expect(worker).not.toMatch(/from\s+["'](node:)?crypto["']/);
  });
});
