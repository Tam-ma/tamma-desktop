/**
 * Shared safe Markdown renderer for chat replies and review panels.
 *
 * Parses CommonMark/GFM with `marked` and sanitizes the output with `DOMPurify`
 * using a strict tag/attribute allowlist. External links are validated against
 * the same rule as the Tauri `open_externally` broker (`https://` anywhere,
 * `http://` only on loopback, no embedded credentials, max 2048 chars).
 */
import DOMPurify from "dompurify";
import { Marked, type Tokens } from "marked";

const MAX_EXTERNAL_URL_LEN = 2048;

const ALLOWED_TAGS = [
  "p",
  "br",
  "strong",
  "b",
  "em",
  "i",
  "code",
  "pre",
  "ul",
  "ol",
  "li",
  "blockquote",
  "a",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "hr",
  "del",
  "s",
];

const ALLOWED_ATTR = ["href", "title", "rel"];

/** Escapes HTML special characters for plain-text fallback. */
export function escapeHtml(text: string): string {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

/**
 * Validates an external URL against the host broker policy:
 * `https://` anywhere, `http://` only on loopback (`localhost`, `127.0.0.1`, `[::1]`),
 * no embedded credentials, max 2048 characters.
 */
export function safeExternalHref(raw: string | null | undefined): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (trimmed.length === 0 || trimmed.length > MAX_EXTERNAL_URL_LEN) return null;
  let url: URL;
  try {
    url = new URL(trimmed);
  } catch {
    return null;
  }
  if (url.username || url.password) return null;
  const host = url.hostname.toLowerCase();
  const loopback = host === "localhost" || host === "127.0.0.1" || host === "[::1]" || host === "::1";
  if (url.protocol === "https:" || (url.protocol === "http:" && loopback)) {
    return url.toString();
  }
  return null;
}

const markedInstance = new Marked({
  gfm: true,
  breaks: true,
  renderer: {
    link(this, { href, title, tokens }: Tokens.Link): string {
      const label = this.parser.parseInline(tokens);
      const safe = safeExternalHref(href);
      if (!safe) return label;
      const titleAttr = title ? ` title="${escapeHtml(title)}"` : "";
      return `<a href="${escapeHtml(safe)}"${titleAttr} rel="noopener noreferrer">${label}</a>`;
    },
    image({ text }: Tokens.Image): string {
      return escapeHtml(text ?? "");
    },
  },
});

let hookInstalled = false;

function ensurePurifyHook(): void {
  if (hookInstalled || typeof DOMPurify.addHook !== "function") return;
  hookInstalled = true;
  DOMPurify.addHook("afterSanitizeAttributes", (node) => {
    if (node.tagName === "A") {
      const safe = safeExternalHref(node.getAttribute("href"));
      if (safe) {
        node.setAttribute("href", safe);
        node.setAttribute("rel", "noopener noreferrer");
      } else {
        node.removeAttribute("href");
      }
    }
  });
}

/**
 * Renders untrusted Markdown into strictly sanitized HTML safe for `{@html}`.
 * Fails closed to HTML-escaped plain text if DOMPurify cannot initialize.
 */
export function renderMarkdown(source: string): string {
  if (!source) return "";
  if (typeof window === "undefined" || typeof DOMPurify.sanitize !== "function") {
    return escapeHtml(source);
  }
  ensurePurifyHook();
  const parsed = markedInstance.parse(source, { async: false });
  return DOMPurify.sanitize(parsed, {
    ALLOWED_TAGS,
    ALLOWED_ATTR,
    ALLOW_DATA_ATTR: false,
    ALLOW_UNKNOWN_PROTOCOLS: false,
  });
}
