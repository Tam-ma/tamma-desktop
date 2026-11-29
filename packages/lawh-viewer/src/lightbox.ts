/**
 * Media / SVG lightbox contract (Story D10-2). Pure state machine shared by the app and
 * mobile shells: arrow keys mirror in RTL, zoom is clamped, pan is bounded by zoom, focus
 * returns to the opener on close, and SVG is only ever rendered through `<img>` (never
 * inlined), so embedded scripts cannot run in the host.
 */

export type MediaKind = "image" | "svg" | "video";

export interface MediaItem {
  readonly kind: MediaKind;
  readonly src: string;
  readonly alt: string;
}

export interface LightboxState {
  readonly open: boolean;
  readonly index: number;
  readonly zoom: number;
  readonly panX: number;
  readonly panY: number;
  /** Element id to refocus when the lightbox closes. */
  readonly returnFocus: string | null;
}

export const MIN_ZOOM = 1;
export const MAX_ZOOM = 4;
const ZOOM_STEP = 0.5;

export const CLOSED: LightboxState = { open: false, index: 0, zoom: 1, panX: 0, panY: 0, returnFocus: null };

export function renderMode(item: MediaItem): "img" | "video" {
  return item.kind === "video" ? "video" : "img";
}

function clamp(v: number, lo: number, hi: number): number {
  return Math.min(hi, Math.max(lo, v)) + 0;
}

export function openAt(items: readonly MediaItem[], index: number, returnFocus: string | null): LightboxState {
  if (items.length === 0) return CLOSED;
  return { open: true, index: clamp(Math.trunc(index), 0, items.length - 1), zoom: 1, panX: 0, panY: 0, returnFocus };
}

export interface KeyResult {
  readonly state: LightboxState;
  /** Set when the lightbox closed: the element to focus. */
  readonly focus?: string | null;
}

export function onKey(s: LightboxState, key: string, count: number, dir: "ltr" | "rtl"): KeyResult {
  if (!s.open || count === 0) return { state: s };
  const step = (delta: number): LightboxState => ({ ...s, index: (s.index + delta + count) % count, zoom: 1, panX: 0, panY: 0 });
  const forward = dir === "rtl" ? -1 : 1;
  switch (key) {
    case "ArrowRight":
      return { state: step(forward) };
    case "ArrowLeft":
      return { state: step(-forward) };
    case "+":
    case "=":
      return { state: zoomBy(s, ZOOM_STEP) };
    case "-":
      return { state: zoomBy(s, -ZOOM_STEP) };
    case "0":
      return { state: { ...s, zoom: 1, panX: 0, panY: 0 } };
    case "Escape":
      return { state: CLOSED, focus: s.returnFocus };
    default:
      return { state: s };
  }
}

export function zoomBy(s: LightboxState, delta: number): LightboxState {
  const zoom = clamp(s.zoom + delta, MIN_ZOOM, MAX_ZOOM);
  return { ...s, zoom, ...boundPan(s.panX, s.panY, zoom) };
}

function boundPan(x: number, y: number, zoom: number): { panX: number; panY: number } {
  // Pan is expressed as a fraction of the viewport; at zoom z the image overflows by (z-1)/2.
  const limit = (zoom - 1) / 2;
  return { panX: clamp(x, -limit, limit), panY: clamp(y, -limit, limit) };
}

export function pan(s: LightboxState, dx: number, dy: number, dir: "ltr" | "rtl"): LightboxState {
  if (!s.open) return s;
  const x = s.panX + (dir === "rtl" ? -dx : dx);
  return { ...s, ...boundPan(x, s.panY + dy, s.zoom) };
}
