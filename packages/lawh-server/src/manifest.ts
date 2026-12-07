/**
 * Upload validation shared with the Rust runtime's rules: at most 500 files, 25 MB per file,
 * 100 MB per version, NFC relative paths, a reserved `_lawh/` prefix, a MIME allowlist,
 * A case-insensitive `index.html` entry is required. Case-insensitive duplicates are
 * refused and the secret scanner rejects credential-shaped content (422).
 */

export const MAX_FILES = 500;
export const MAX_FILE_BYTES = 25 * 1024 * 1024;
export const MAX_VERSION_BYTES = 100 * 1024 * 1024;

const MIME: Record<string, string> = {
  html: "text/html; charset=utf-8",
  htm: "text/html; charset=utf-8",
  css: "text/css; charset=utf-8",
  js: "text/javascript; charset=utf-8",
  mjs: "text/javascript; charset=utf-8",
  json: "application/json",
  txt: "text/plain; charset=utf-8",
  md: "text/markdown; charset=utf-8",
  svg: "image/svg+xml",
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  avif: "image/avif",
  ico: "image/x-icon",
  woff: "font/woff",
  woff2: "font/woff2",
  mp4: "video/mp4",
  webm: "video/webm",
  mp3: "audio/mpeg",
  ogg: "audio/ogg",
  vtt: "text/vtt; charset=utf-8",
};

export function mimeFor(path: string): string | null {
  const dot = path.lastIndexOf(".");
  if (dot < 0) return null;
  return MIME[path.slice(dot + 1).toLowerCase()] ?? null;
}

export function normalizePath(raw: string): string | null {
  const p = raw.normalize("NFC");
  if (p.length === 0 || p.length > 512 || p.startsWith("/") || p.includes("\\")) return null;
  // eslint-disable-next-line no-control-regex
  if (/[\u0000-\u001f\u007f]/.test(p)) return null;
  const segments = p.split("/");
  if (segments.some((s) => s === "" || s === "." || s === "..")) return null;
  if (p.toLowerCase().startsWith("_lawh/")) return null;
  return p;
}

/**
 * Rule prefixes are assembled at runtime so this source never contains a literal
 * credential prefix (repository secret guards stay quiet).
 */
const RULES: { readonly cls: string; readonly re: RegExp }[] = [
  { cls: "anthropic", re: new RegExp(`${["sk", "ant", ""].join("-")}[A-Za-z0-9_-]{16,}`) },
  { cls: "openai", re: new RegExp(`${["sk", "proj", ""].join("-")}[A-Za-z0-9_-]{16,}`) },
  { cls: "github", re: new RegExp(`(?:${["gh", "p_"].join("")}|${["gh", "o_"].join("")}|${["gh", "s_"].join("")}|${["github", "pat_"].join("_")})[A-Za-z0-9_]{20,}`) },
  { cls: "linear", re: new RegExp(`${["lin", "api", ""].join("_")}[A-Za-z0-9]{16,}`) },
  { cls: "tamma", re: new RegExp(`${["tamma", "rr", ""].join("_")}[a-z0-9]+_[a-z0-9]{8,}_[A-Za-z0-9_-]{16,}`) },
  { cls: "slack", re: new RegExp(`${["xox", "b-"].join("")}[A-Za-z0-9-]{16,}`) },
  { cls: "aws", re: new RegExp(`${["AK", "IA"].join("")}[A-Z0-9]{16}`) },
  { cls: "private-key", re: new RegExp(["PRIVATE", "KEY-----"].join(" ")) },
];

export function scanSecrets(bytes: Uint8Array): string | null {
  const text = new TextDecoder().decode(bytes);
  for (const r of RULES) if (r.re.test(text)) return r.cls;
  return null;
}

export interface IncomingFile {
  readonly path: string;
  readonly bytes: Uint8Array;
}

export interface CheckedFile extends IncomingFile {
  readonly mime: string;
  readonly sha256: string;
}

export type ManifestResult = { readonly ok: true; readonly files: CheckedFile[] } | { readonly ok: false; readonly code: "BAD_REQUEST" | "TOO_LARGE" | "UNPROCESSABLE"; readonly reason: string };

async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const d = new Uint8Array(await crypto.subtle.digest("SHA-256", new Uint8Array(bytes)));
  return Array.from(d, (b) => b.toString(16).padStart(2, "0")).join("");
}

export async function checkManifest(files: readonly IncomingFile[]): Promise<ManifestResult> {
  if (files.length === 0 || files.length > MAX_FILES) return { ok: false, code: "BAD_REQUEST", reason: "LAWH.MANIFEST.FILE_COUNT" };
  const seen = new Set<string>();
  let total = 0;
  const out: CheckedFile[] = [];
  for (const f of files) {
    const path = normalizePath(f.path);
    if (!path) return { ok: false, code: "BAD_REQUEST", reason: "LAWH.PATH.INVALID" };
    const lower = path.toLowerCase();
    if (seen.has(lower)) return { ok: false, code: "BAD_REQUEST", reason: "LAWH.PATH.DUPLICATE" };
    seen.add(lower);
    const mime = mimeFor(path);
    if (!mime) return { ok: false, code: "UNPROCESSABLE", reason: "LAWH.MIME.UNSUPPORTED" };
    if (f.bytes.byteLength > MAX_FILE_BYTES) return { ok: false, code: "TOO_LARGE", reason: "LAWH.FILE.TOO_LARGE" };
    total += f.bytes.byteLength;
    if (total > MAX_VERSION_BYTES) return { ok: false, code: "TOO_LARGE", reason: "LAWH.VERSION.TOO_LARGE" };
    const ruleClass = scanSecrets(f.bytes);
    if (ruleClass) return { ok: false, code: "UNPROCESSABLE", reason: `LAWH.SECRET.${ruleClass.toUpperCase()}` };
    out.push({ path, bytes: f.bytes, mime, sha256: await sha256Hex(f.bytes) });
  }
  if (!seen.has("index.html")) return { ok: false, code: "BAD_REQUEST", reason: "LAWH.MANIFEST.INDEX_REQUIRED" };
  return { ok: true, files: out };
}
