/**
 * Opacity gate (story AC2, implementation plan D7): a deliberately blunt static
 * scan proving the relay source has no decryption capability and never
 * inspects ciphertext or logs content.
 *
 * Rules run over every relay-reachable source — `apps/relay/src`,
 * `packages/saqr-relay/src` and `packages/saqr-protocol/src` (minus the
 * endpoint-only modules listed in `ENDPOINT_ONLY`, which the relay may never
 * import) — with comments and string literals blanked
 * (so prose like "the relay never decrypts" is fine), except the import rule,
 * which reads module specifiers. A violation can only be waived with an
 * inline `// opacity-allow(<rule>): <justification>` on the same or previous
 * line, or a file-scoped allow-list entry below — both require a written
 * justification, reviewed like the motion lint.
 *
 * Usage: `pnpm --filter @tamma/relay opacity:check` (exit 1 on violations).
 */

import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export type RuleId = "crypto-import" | "decrypt-api" | "payload-decode" | "ciphertext-access" | "console";

export interface Violation {
  readonly file: string;
  readonly line: number;
  readonly rule: RuleId;
  readonly excerpt: string;
}

/** Modules that provide (or wrap) decryption / key agreement. */
const FORBIDDEN_MODULES: readonly RegExp[] = [
  /^(node:)?crypto$/,
  /^(node:)?tls$/,
  /^libsodium/,
  /sodium/,
  /^tweetnacl/,
  /^@noble\//,
  /^@stablelib\//,
  /^@scure\//,
  /noise/i,
  /^jose$/,
  /^node-forge$/,
  /^crypto-js/,
  /^openpgp/,
  /^@peculiar\//,
  // Endpoint-only Saqr modules: key derivation and envelope opening.
  /^@tamma\/saqr-protocol\/sealed/,
];

interface PatternRule {
  readonly id: Exclude<RuleId, "crypto-import">;
  readonly pattern: RegExp;
  readonly description: string;
}

const PATTERN_RULES: readonly PatternRule[] = [
  {
    id: "decrypt-api",
    pattern:
      /\b[dD]ecrypt\w*|\w[a-z]Decrypt\w*|\bDECRYPT|Decipher|\bunwrapKey\b|\bderive(Key|Bits)\b|\bopen(Sealed|Box)\b|[a-z]_open\b|\b[dD]ecapsulate\w*/,
    description: "decryption / key-agreement API",
  },
  {
    id: "payload-decode",
    pattern: /\bTextDecoder\b/,
    description: "byte-to-text decoding (only the routing header may be decoded)",
  },
  {
    id: "ciphertext-access",
    pattern: /\.\s*(ciphertext|payload|plaintext|body)\b(?!\s*\()/,
    description: "access to frame content fields",
  },
  {
    id: "console",
    pattern: /\bconsole\s*\./,
    description: "direct console logging (use the counters-only RelayLogger)",
  },
];

/**
 * File-scoped allow-list. Every entry needs a justification; keep it short.
 * Paths are relative to `apps/relay/src`.
 */
export const FILE_ALLOWLIST: Readonly<Record<string, Readonly<Partial<Record<RuleId, string>>>>> = {
  "envelope.ts": {
    "payload-decode":
      "Decodes ONLY the bounded routing-header region [5, 5+N) of a frame; the ciphertext region is never read.",
  },
  "dpop.ts": {
    "payload-decode": "Decodes DPoP proof JWT segments from the HTTP request header, never frame bytes.",
  },
  "push.ts": {
    "ciphertext-access":
      "`payload.wakeCode` is the content-free wake payload the relay itself builds ({ wakeCode } only).",
  },
};

const INLINE_ALLOW = /opacity-allow\(([a-z-]+)\):\s*(.{10,})/;

/** Blank comments and string/template literals, preserving line structure. */
export function stripCommentsAndStrings(source: string): string {
  let out = "";
  let i = 0;
  const n = source.length;
  while (i < n) {
    const c = source[i] as string;
    const next = source[i + 1];
    if (c === "/" && next === "/") {
      while (i < n && source[i] !== "\n") {
        out += " ";
        i += 1;
      }
      continue;
    }
    if (c === "/" && next === "*") {
      while (i < n && !(source[i] === "*" && source[i + 1] === "/")) {
        out += source[i] === "\n" ? "\n" : " ";
        i += 1;
      }
      out += "  ";
      i += 2;
      continue;
    }
    if (c === '"' || c === "'" || c === "`") {
      const quote = c;
      out += quote;
      i += 1;
      while (i < n && source[i] !== quote) {
        if (source[i] === "\\") {
          out += "  ";
          i += 2;
          continue;
        }
        if (quote === "`" && source[i] === "$" && source[i + 1] === "{") {
          // keep template expressions as code
          let depth = 0;
          while (i < n) {
            const ch = source[i] as string;
            out += ch;
            i += 1;
            if (ch === "{") depth += 1;
            else if (ch === "}") {
              depth -= 1;
              if (depth === 0) break;
            }
          }
          continue;
        }
        out += source[i] === "\n" ? "\n" : " ";
        i += 1;
      }
      out += quote;
      i += 1;
      continue;
    }
    out += c;
    i += 1;
  }
  return out;
}

const IMPORT_PATTERNS: readonly RegExp[] = [
  /\bfrom\s*["']([^"']+)["']/g,
  /\bimport\s*\(\s*["']([^"']+)["']\s*\)/g,
  /\brequire\s*\(\s*["']([^"']+)["']\s*\)/g,
  /^\s*import\s*["']([^"']+)["']/gm,
];

function lineOf(source: string, index: number): number {
  let line = 1;
  for (let i = 0; i < index; i += 1) if (source.charCodeAt(i) === 10) line += 1;
  return line;
}

function inlineAllowed(lines: readonly string[], line: number, rule: RuleId): boolean {
  for (const candidate of [lines[line - 1], lines[line - 2]]) {
    const match = candidate ? INLINE_ALLOW.exec(candidate) : null;
    if (match && match[1] === rule) return true;
  }
  return false;
}

/** Scan one source file. `file` is relative to `src/` (used for allow-listing). */
export function scanSource(file: string, source: string): Violation[] {
  const violations: Violation[] = [];
  const lines = source.split("\n");
  const fileAllow = FILE_ALLOWLIST[file] ?? {};

  for (const pattern of IMPORT_PATTERNS) {
    pattern.lastIndex = 0;
    for (let match = pattern.exec(source); match; match = pattern.exec(source)) {
      const specifier = match[1] ?? "";
      if (!FORBIDDEN_MODULES.some((re) => re.test(specifier))) continue;
      const line = lineOf(source, match.index);
      if (fileAllow["crypto-import"] || inlineAllowed(lines, line, "crypto-import")) continue;
      violations.push({ file, line, rule: "crypto-import", excerpt: (lines[line - 1] ?? "").trim() });
    }
  }

  const code = stripCommentsAndStrings(source).split("\n");
  code.forEach((text, index) => {
    const line = index + 1;
    for (const rule of PATTERN_RULES) {
      if (!rule.pattern.test(text)) continue;
      if (fileAllow[rule.id] || inlineAllowed(lines, line, rule.id)) continue;
      violations.push({ file, line, rule: rule.id, excerpt: (lines[index] ?? "").trim() });
    }
  });
  return violations;
}

function listTsFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) out.push(...listTsFiles(full));
    else if (entry.endsWith(".ts")) out.push(full);
  }
  return out.sort();
}

const APP_DIR = resolve(dirname(fileURLToPath(import.meta.url)), "..");
export const RELAY_SRC_DIR = resolve(APP_DIR, "src");
export const SAQR_RELAY_SRC_DIR = resolve(APP_DIR, "..", "..", "packages", "saqr-relay", "src");
export const SAQR_PROTOCOL_SRC_DIR = resolve(APP_DIR, "..", "..", "packages", "saqr-protocol", "src");

/**
 * `@tamma/saqr-protocol` modules that only endpoints (phone, host) use. They
 * derive keys and open envelopes, so they are excluded from the scan and the
 * relay is forbidden from importing them (see `FORBIDDEN_MODULES`).
 */
export const ENDPOINT_ONLY: readonly string[] = ["sealed.ts"];

/** Every directory whose code runs inside the relay. */
export const RELAY_SOURCE_ROOTS: readonly { readonly dir: string; readonly exclude: readonly string[] }[] = [
  { dir: RELAY_SRC_DIR, exclude: [] },
  { dir: SAQR_RELAY_SRC_DIR, exclude: [] },
  { dir: SAQR_PROTOCOL_SRC_DIR, exclude: ENDPOINT_ONLY },
];

export function scanDirectory(srcDir?: string): { files: string[]; violations: Violation[] } {
  const roots = srcDir === undefined ? RELAY_SOURCE_ROOTS : [{ dir: srcDir, exclude: [] as readonly string[] }];
  const files: string[] = [];
  const violations: Violation[] = [];
  for (const root of roots) {
    for (const full of listTsFiles(root.dir)) {
      const rel = relative(root.dir, full).split("\\").join("/");
      if (root.exclude.includes(rel)) continue;
      files.push(rel);
      violations.push(...scanSource(rel, readFileSync(full, "utf8")));
    }
  }
  return { files, violations };
}

function main(): void {
  const { files, violations } = scanDirectory();
  const out = process.stdout;
  if (violations.length === 0) {
    out.write(`opacity gate: ${files.length} files clean (no decrypt APIs, no payload inspection, no content logs)\n`);
    return;
  }
  for (const v of violations) out.write(`${v.file}:${v.line} [${v.rule}] ${v.excerpt}\n`);
  out.write(`opacity gate: ${violations.length} violation(s)\n`);
  process.exitCode = 1;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
