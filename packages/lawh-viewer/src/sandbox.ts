/**
 * Opaque-origin sandbox host (Story D10-2). The frame gets `sandbox="allow-scripts"` only:
 * never `allow-same-origin` (it would share the content origin's storage and break the
 * opaque-origin guarantee), never top navigation, popups, forms, downloads or modals.
 */

export const SANDBOX = "allow-scripts" as const;
export const REFERRER_POLICY = "no-referrer" as const;
const FORBIDDEN_TOKENS = [
  "allow-same-origin",
  "allow-top-navigation",
  "allow-top-navigation-by-user-activation",
  "allow-top-navigation-to-custom-protocols",
  "allow-popups",
  "allow-popups-to-escape-sandbox",
  "allow-forms",
  "allow-modals",
  "allow-downloads",
  "allow-storage-access-by-user-activation",
  "allow-pointer-lock",
  "allow-presentation",
  "allow-orientation-lock",
];

export interface FrameAttributes {
  readonly src: string;
  readonly sandbox: typeof SANDBOX;
  readonly referrerpolicy: typeof REFERRER_POLICY;
  readonly allow: string;
  readonly loading: "lazy";
  readonly title: string;
  readonly credentialless: "";
}

/** Attributes for a content frame; `src` must be on the exact content origin. */
export function frameAttributes(src: string, contentOrigin: string, title: string): FrameAttributes {
  const url = new URL(src);
  if (url.origin !== contentOrigin || url.protocol !== "https:" || url.username || url.password) {
    throw new RangeError("frame source must be on the exact content origin");
  }
  return { src: url.toString(), sandbox: SANDBOX, referrerpolicy: REFERRER_POLICY, allow: "", loading: "lazy", title: title.slice(0, 200), credentialless: "" };
}

/** Rejects any sandbox token list wider than `allow-scripts`. */
export function assertSandbox(tokens: string): void {
  const list = tokens.trim().split(/\s+/).filter(Boolean);
  if (list.length !== 1 || list[0] !== SANDBOX || list.some((t) => FORBIDDEN_TOKENS.includes(t))) {
    throw new RangeError("content frames must be sandboxed with allow-scripts only");
  }
}

/** Minimal element surface so the helper works in the app shell and in tests. */
export interface FrameElementLike {
  setAttribute(name: string, value: string): void;
  getAttribute(name: string): string | null;
}

export function applyFrameAttributes(el: FrameElementLike, attrs: FrameAttributes): void {
  // Sandbox first: it must be in place before `src` triggers navigation.
  el.setAttribute("sandbox", attrs.sandbox);
  el.setAttribute("referrerpolicy", attrs.referrerpolicy);
  el.setAttribute("allow", attrs.allow);
  el.setAttribute("loading", attrs.loading);
  el.setAttribute("credentialless", attrs.credentialless);
  el.setAttribute("title", attrs.title);
  el.setAttribute("src", attrs.src);
  assertSandbox(el.getAttribute("sandbox") ?? "");
}
