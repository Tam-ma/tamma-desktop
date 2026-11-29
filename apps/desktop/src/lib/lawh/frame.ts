/**
 * Desktop glue for `@tamma/lawh-viewer` (D10-2 contract, D6-6 locale bridge).
 *
 * - Content frames are built ONLY through the package's `frameAttributes` /
 *   `applyFrameAttributes` (opaque origin, `sandbox="allow-scripts"`, exact
 *   content origin, no referrer); `assertSandbox` re-checks after mount.
 * - The host appearance (`data-lawh-mode` / `data-lawh-lang`) follows the
 *   app theme and locale through `ContentBridge.setAppearance`.
 * - Every trusted control (link confirmation, lightbox, outline, open
 *   externally) renders outside the frame.
 */
import { safeHttpsLink, type FrameAttributes, type Lang, type Mode, frameAttributes } from "@tamma/lawh-viewer";
import type { Locale } from "../i18n/i18n.svelte";
import type { ResolvedTheme } from "../stores/ui.svelte";

/** Content origin the demo daemon signs URLs for (never a real host). */
export const DEMO_CONTENT_ORIGIN = "https://content.lawh.example.invalid";

/**
 * The pinned Lawh content origin: build-time `VITE_LAWH_CONTENT_ORIGIN` for
 * live tammad, the demo origin for demo sessions, otherwise none (frames stay
 * unmounted with an honest reason).
 */
export function contentOrigin(source: "tammad" | "demo" | null, configured: string | undefined = import.meta.env?.["VITE_LAWH_CONTENT_ORIGIN"] as string | undefined): string | null {
  if (configured) {
    const href = safeHttpsLink(configured);
    if (href) return new URL(href).origin;
  }
  return source === "demo" ? DEMO_CONTENT_ORIGIN : null;
}

export type FramePlan = { ok: true; attrs: FrameAttributes } | { ok: false; reason: "no_content" | "no_origin" | "origin_mismatch" };

/** Validate a decision's content URL against the pinned origin via the package helper. */
export function planFrame(contentUrl: string | null | undefined, origin: string | null, title: string): FramePlan {
  if (!contentUrl) return { ok: false, reason: "no_content" };
  if (!origin) return { ok: false, reason: "no_origin" };
  try {
    return { ok: true, attrs: frameAttributes(contentUrl, origin, title) };
  } catch {
    return { ok: false, reason: "origin_mismatch" };
  }
}

export function lawhMode(theme: ResolvedTheme): Mode {
  return theme === "light" ? "light" : "dark";
}

export function lawhLang(locale: Locale): Lang {
  return locale;
}

/** Media URL for lightbox item `index` of a content version (same pinned origin, https only). */
export function mediaUrl(contentUrl: string, index: number): string | null {
  const href = safeHttpsLink(contentUrl);
  if (!href) return null;
  const u = new URL(href);
  const base = u.pathname.slice(0, u.pathname.lastIndexOf("/") + 1);
  return `${u.origin}${base}media/${Math.max(0, Math.trunc(index))}`;
}
