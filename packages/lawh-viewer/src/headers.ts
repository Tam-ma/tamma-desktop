/**
 * Response headers for the exact content origin (Story D10-2). Published HTML is untrusted:
 * it renders only inside an opaque-origin sandboxed frame embedded by the app origin, never
 * as a top-level document, never with network egress and never cached.
 */

export interface ContentHeaderOptions {
  /** Exact app origin(s) allowed to frame content (no wildcards). */
  readonly frameAncestors: readonly string[];
  readonly mime: string;
}

const ORIGIN = /^https:\/\/[a-z0-9.-]+(?::\d{1,5})?$/;

/**
 * The Tamma Desktop shell's own document origins (Tauri: `tauri://localhost` on macOS/Linux,
 * `http(s)://tauri.localhost` on Windows). They are exact, fixed values, so hosted content can
 * render in the Desktop Decisions tab without allowing any other non-https ancestor.
 */
export const DESKTOP_FRAME_ANCESTORS = ["tauri://localhost", "http://tauri.localhost", "https://tauri.localhost"] as const;

function allowedAncestor(origin: string): boolean {
  return ORIGIN.test(origin) || (DESKTOP_FRAME_ANCESTORS as readonly string[]).includes(origin);
}

export function contentSecurityPolicy(frameAncestors: readonly string[]): string {
  if (frameAncestors.length === 0 || frameAncestors.some((o) => !allowedAncestor(o))) {
    throw new RangeError("frame-ancestors must list exact https origins");
  }
  return [
    "default-src 'none'",
    "script-src 'self' 'unsafe-inline'",
    "style-src 'self' 'unsafe-inline'",
    "img-src 'self' data: blob:",
    "media-src 'self' blob:",
    "font-src 'self' data:",
    "connect-src 'none'",
    "form-action 'none'",
    "base-uri 'none'",
    "object-src 'none'",
    "worker-src 'none'",
    "manifest-src 'none'",
    `frame-ancestors ${frameAncestors.join(" ")}`,
    // Forces an opaque origin even if the frame's own sandbox attribute were stripped.
    "sandbox allow-scripts",
  ].join("; ");
}

export function contentHeaders(o: ContentHeaderOptions): Record<string, string> {
  return {
    "content-type": o.mime,
    "content-security-policy": contentSecurityPolicy(o.frameAncestors),
    "x-content-type-options": "nosniff",
    "referrer-policy": "no-referrer",
    "cache-control": "no-store",
    vary: "Sec-Fetch-Dest",
    "cross-origin-opener-policy": "same-origin",
    "permissions-policy": "camera=(), microphone=(), geolocation=(), payment=(), usb=(), clipboard-read=(), clipboard-write=()",
  };
}

/** Headers for every content-origin 404 (unknown, unauthorized, expired, top-level). */
export function notFoundHeaders(): Record<string, string> {
  return {
    "content-type": "text/plain; charset=utf-8",
    "x-content-type-options": "nosniff",
    "referrer-policy": "no-referrer",
    "cache-control": "no-store",
    vary: "Sec-Fetch-Dest",
  };
}

const ASSET_DESTS = new Set(["image", "style", "script", "font", "video", "audio", "track", "empty"]);

/**
 * Fetch-metadata gate. HTML documents load only as frames (`Sec-Fetch-Dest: iframe`); a
 * top-level navigation (`document`) or a missing header gets the uniform 404. Assets load
 * only as subresources and never as documents, frames, embeds or objects.
 */
export function fetchDestAllowed(dest: string | null, isHtml: boolean): boolean {
  if (dest === null) return false;
  const d = dest.toLowerCase();
  if (isHtml) return d === "iframe" || d === "frame";
  return ASSET_DESTS.has(d);
}
