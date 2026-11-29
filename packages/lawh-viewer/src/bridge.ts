/**
 * Host side of the untrusted content bridge (Story D10-2).
 *
 * Every message from a content frame is hostile input. A message is accepted only if it
 * comes from the bound frame window, from the opaque origin (`"null"`), carries the current
 * frame generation (bumped on every navigation / version switch), matches a strict bounded
 * schema and fits the rate limits. Outbound links additionally need https, no credentials
 * and a recent user activation observed by the host. Rejections return a reason code; they
 * never echo or log the payload.
 */

export const BRIDGE_VERSION = 1 as const;
export const MODES = ["light", "dark"] as const;
export const LANGS = ["en", "ar"] as const;
export type Mode = (typeof MODES)[number];
export type Lang = (typeof LANGS)[number];

export const LIMITS = {
  maxOutline: 200,
  maxText: 200,
  maxUrl: 2048,
  maxMessageBytes: 64 * 1024,
  ratePerSecond: 20,
  burst: 40,
  linkIntervalMs: 1000,
  activationWindowMs: 5000,
} as const;

const ANCHOR = /^[A-Za-z0-9_-]{1,64}$/;

export interface OutlineEntry {
  readonly id: string;
  readonly title: string;
  readonly level: 1 | 2 | 3;
}

export type BridgeRequest =
  | { readonly type: "ready" }
  | { readonly type: "outline"; readonly entries: readonly OutlineEntry[] }
  | { readonly type: "scroll"; readonly anchor: string }
  | { readonly type: "media"; readonly index: number; readonly kind: "image" | "svg" | "video" }
  | { readonly type: "link"; readonly href: string };

export type DropReason =
  | "SOURCE"
  | "ORIGIN"
  | "GENERATION"
  | "SHAPE"
  | "TOO_LARGE"
  | "RATE_LIMITED"
  | "LINK_SCHEME"
  | "LINK_ACTIVATION";

export type BridgeResult = { readonly ok: true; readonly request: BridgeRequest } | { readonly ok: false; readonly reason: DropReason };

export interface MessageEventLike {
  readonly source: unknown;
  readonly origin: string;
  readonly data: unknown;
}

export interface BridgeHost {
  /** The bound frame's `contentWindow`. */
  readonly frameWindow: unknown;
  readonly now: () => number;
  /** Timestamp of the host's last trusted user activation over the frame, if any. */
  readonly lastActivation: () => number | null;
  readonly onRequest: (request: BridgeRequest) => void;
  /** Posts to the frame (`targetOrigin` must be `"*"` for opaque origins; the generation binds it). */
  readonly post: (message: unknown) => void;
}

function isPlainObject(v: unknown): v is Record<string, unknown> {
  if (typeof v !== "object" || v === null || Array.isArray(v)) return false;
  const proto: unknown = Object.getPrototypeOf(v);
  return proto === Object.prototype || proto === null;
}

function own(o: Record<string, unknown>, key: string): unknown {
  return Object.prototype.hasOwnProperty.call(o, key) ? o[key] : undefined;
}

function boundedText(v: unknown, max: number): string | null {
  return typeof v === "string" && v.length <= max ? v : null;
}

function approxSize(v: unknown): number {
  try {
    return JSON.stringify(v)?.length ?? 0;
  } catch {
    return Number.POSITIVE_INFINITY;
  }
}

export function parseRequest(payload: unknown): BridgeRequest | null {
  if (!isPlainObject(payload)) return null;
  const type = own(payload, "type");
  switch (type) {
    case "ready":
      return { type };
    case "outline": {
      const entries = own(payload, "entries");
      if (!Array.isArray(entries) || entries.length > LIMITS.maxOutline) return null;
      const out: OutlineEntry[] = [];
      for (const e of entries) {
        if (!isPlainObject(e)) return null;
        const id = boundedText(own(e, "id"), 64);
        const title = boundedText(own(e, "title"), LIMITS.maxText);
        const level = own(e, "level");
        if (!id || !ANCHOR.test(id) || title === null || (level !== 1 && level !== 2 && level !== 3)) return null;
        out.push({ id, title, level });
      }
      return { type, entries: out };
    }
    case "scroll": {
      const anchor = boundedText(own(payload, "anchor"), 64);
      return anchor && ANCHOR.test(anchor) ? { type, anchor } : null;
    }
    case "media": {
      const index = own(payload, "index");
      const kind = own(payload, "kind");
      if (typeof index !== "number" || !Number.isInteger(index) || index < 0 || index > 999) return null;
      if (kind !== "image" && kind !== "svg" && kind !== "video") return null;
      return { type, index, kind };
    }
    case "link": {
      const href = boundedText(own(payload, "href"), LIMITS.maxUrl);
      return href ? { type, href } : null;
    }
    default:
      return null;
  }
}

/** Only absolute https URLs without credentials; returns the normalized href. */
export function safeHttpsLink(href: string): string | null {
  let url: URL;
  try {
    url = new URL(href);
  } catch {
    return null;
  }
  if (url.protocol !== "https:" || url.username || url.password || !url.hostname) return null;
  return url.toString();
}

export class ContentBridge {
  private generation = 1;
  private tokens: number = LIMITS.burst;
  private refilledAt: number;
  private lastLinkAt = Number.NEGATIVE_INFINITY;
  private appearance: { mode: Mode; lang: Lang } = { mode: "light", lang: "en" };

  constructor(private readonly host: BridgeHost) {
    this.refilledAt = host.now();
  }

  get currentGeneration(): number {
    return this.generation;
  }

  /** Call on every navigation / version switch: stale frames can no longer speak. */
  rebind(): number {
    this.generation += 1;
    this.tokens = LIMITS.burst;
    this.post({ type: "appearance", ...this.appearance });
    return this.generation;
  }

  setAppearance(mode: Mode, lang: Lang): void {
    if (!MODES.includes(mode) || !LANGS.includes(lang)) throw new RangeError("unsupported appearance");
    this.appearance = { mode, lang };
    this.post({ type: "appearance", mode, lang });
  }

  private post(body: Record<string, unknown>): void {
    this.host.post({ v: BRIDGE_VERSION, generation: this.generation, ...body });
  }

  private take(): boolean {
    const now = this.host.now();
    this.tokens = Math.min(LIMITS.burst, this.tokens + ((now - this.refilledAt) / 1000) * LIMITS.ratePerSecond);
    this.refilledAt = now;
    if (this.tokens < 1) return false;
    this.tokens -= 1;
    return true;
  }

  handle(event: MessageEventLike): BridgeResult {
    if (event.source !== this.host.frameWindow) return { ok: false, reason: "SOURCE" };
    if (event.origin !== "null") return { ok: false, reason: "ORIGIN" };
    if (approxSize(event.data) > LIMITS.maxMessageBytes) return { ok: false, reason: "TOO_LARGE" };
    const data = event.data;
    if (!isPlainObject(data) || own(data, "v") !== BRIDGE_VERSION) return { ok: false, reason: "SHAPE" };
    if (own(data, "generation") !== this.generation) return { ok: false, reason: "GENERATION" };
    if (!this.take()) return { ok: false, reason: "RATE_LIMITED" };
    const request = parseRequest(own(data, "request"));
    if (!request) return { ok: false, reason: "SHAPE" };
    if (request.type === "link") {
      const href = safeHttpsLink(request.href);
      if (!href) return { ok: false, reason: "LINK_SCHEME" };
      const now = this.host.now();
      const activated = this.host.lastActivation();
      if (activated === null || now - activated > LIMITS.activationWindowMs || now - this.lastLinkAt < LIMITS.linkIntervalMs) {
        return { ok: false, reason: "LINK_ACTIVATION" };
      }
      this.lastLinkAt = now;
      const accepted: BridgeRequest = { type: "link", href };
      this.host.onRequest(accepted);
      return { ok: true, request: accepted };
    }
    if (request.type === "ready") this.post({ type: "appearance", ...this.appearance });
    this.host.onRequest(request);
    return { ok: true, request };
  }
}

/** In-frame side: applies host appearance while preserving the page's own attributes. */
export interface RootLike {
  setAttribute(name: string, value: string): void;
  getAttribute(name: string): string | null;
}

export function applyAppearance(root: RootLike, message: unknown): boolean {
  if (!isPlainObject(message) || own(message, "type") !== "appearance") return false;
  const mode = own(message, "mode");
  const lang = own(message, "lang");
  if (!MODES.includes(mode as Mode) || !LANGS.includes(lang as Lang)) return false;
  root.setAttribute("data-lawh-mode", mode as Mode);
  root.setAttribute("data-lawh-lang", lang as Lang);
  root.setAttribute("dir", lang === "ar" ? "rtl" : "ltr");
  return true;
}

const isSpace = (c: string | undefined): boolean => c === " " || c === "\t" || c === "\n" || c === "\r" || c === "\f";

/** Index just past the `<html` start-tag name (case-insensitive), or -1. Single pass. */
function findHtmlTag(html: string): number {
  const lower = html.toLowerCase();
  let at = lower.indexOf("<html");
  while (at >= 0) {
    const next = lower[at + 5];
    if (next === undefined || next === ">" || next === "/" || isSpace(next)) return at;
    at = lower.indexOf("<html", at + 5);
  }
  return -1;
}

/**
 * Drops our `data-lawh-mode` / `data-lawh-lang` attributes from a start-tag attribute
 * string and keeps every other attribute verbatim. Linear-time hand-written scanner (no
 * backtracking regex over untrusted page markup).
 */
function stripOurAttributes(attrs: string): string {
  let out = "";
  let i = 0;
  const n = attrs.length;
  while (i < n) {
    const begin = i;
    while (i < n && isSpace(attrs[i])) i += 1;
    const nameStart = i;
    while (i < n && !isSpace(attrs[i]) && attrs[i] !== "=") i += 1;
    const name = attrs.slice(nameStart, i).toLowerCase();
    let j = i;
    while (j < n && isSpace(attrs[j])) j += 1;
    if (attrs[j] === "=") {
      j += 1;
      while (j < n && isSpace(attrs[j])) j += 1;
      const q = attrs[j];
      if (q === '"' || q === "'") {
        const close = attrs.indexOf(q, j + 1);
        j = close < 0 ? n : close + 1;
      } else {
        while (j < n && !isSpace(attrs[j])) j += 1;
      }
      i = j;
    }
    if (i === begin) i += 1; // always progress
    if (name !== "data-lawh-mode" && name !== "data-lawh-lang") out += attrs.slice(begin, i);
  }
  return out;
}

/**
 * Rewrites the `<html>` start tag so the published page boots in the host appearance before
 * any script runs; existing attributes other than ours are kept verbatim.
 */
export function preserveRootAttributes(html: string, mode: Mode, lang: Lang): string {
  if (!MODES.includes(mode) || !LANGS.includes(lang)) throw new RangeError("unsupported appearance");
  const ours = ` data-lawh-mode="${mode}" data-lawh-lang="${lang}"`;
  const at = findHtmlTag(html);
  const end = at < 0 ? -1 : html.indexOf(">", at + 5);
  if (at < 0 || end < 0) return `<html${ours}>${html}</html>`;
  const kept = stripOurAttributes(html.slice(at + 5, end));
  return `${html.slice(0, at)}<html${kept}${ours}>${html.slice(end + 1)}`;
}
