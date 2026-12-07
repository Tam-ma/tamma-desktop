import "@testing-library/jest-dom/vitest";

// DOM shims apply only to jsdom suites; node-environment suites skip them.
if (typeof window !== "undefined") {
  // jsdom has no layout engine. Give the virtualized scroller a viewport and
  // rows a height so @tanstack/svelte-virtual computes a realistic window.
  const VIEWPORT = { width: 800, height: 600 };
  const ROW_HEIGHT = 40;
  
  function isScroller(el: Element): boolean {
    return el.hasAttribute("data-virtual-scroller");
  }
  
  Object.defineProperty(HTMLElement.prototype, "clientHeight", {
    configurable: true,
    get(this: HTMLElement) {
      return isScroller(this) ? VIEWPORT.height : 0;
    },
  });
  Object.defineProperty(HTMLElement.prototype, "clientWidth", {
    configurable: true,
    get(this: HTMLElement) {
      return isScroller(this) ? VIEWPORT.width : 0;
    },
  });
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", {
    configurable: true,
    get(this: HTMLElement) {
      return isScroller(this) ? VIEWPORT.height : ROW_HEIGHT;
    },
  });
  Object.defineProperty(HTMLElement.prototype, "offsetWidth", {
    configurable: true,
    get() {
      return VIEWPORT.width;
    },
  });
  
  class ResizeObserverStub {
    observe(): void {}
    unobserve(): void {}
    disconnect(): void {}
  }
  globalThis.ResizeObserver ??= ResizeObserverStub as unknown as typeof ResizeObserver;
  
  Element.prototype.scrollTo ??= function scrollTo() {};
  Element.prototype.scrollIntoView ??= function scrollIntoView() {};
  Element.prototype.hasPointerCapture ??= () => false;
  Element.prototype.releasePointerCapture ??= () => {};
  
  window.matchMedia ??= ((query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia;

  // Node ≥ 25 exposes an experimental global `localStorage` that shadows
  // jsdom's and is unusable without `--localstorage-file`. Use a memory store.
  if (typeof globalThis.localStorage?.clear !== "function") {
    const data = new Map<string, string>();
    const memory: Storage = {
      get length() {
        return data.size;
      },
      clear: () => data.clear(),
      getItem: (k) => data.get(k) ?? null,
      key: (i) => [...data.keys()][i] ?? null,
      removeItem: (k) => void data.delete(k),
      setItem: (k, v) => void data.set(k, String(v)),
    };
    Object.defineProperty(globalThis, "localStorage", { configurable: true, value: memory });
  }
}

// Most suites exercise a signed-in Desktop with web decisions turned on; signed-out and
// opted-out suites turn it off.
// Reset before every test: a Tamma AI status read in one test (which signs out when no
// session is stored) must not carry into the next.
import { beforeEach } from "vitest";
import { lawhAccess } from "../lib/lawh/access.svelte";
lawhAccess.signedIn = true;
lawhAccess.enabled = true;
beforeEach(() => {
  lawhAccess.signedIn = true;
  lawhAccess.enabled = true;
});
