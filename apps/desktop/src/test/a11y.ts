/**
 * Interactive-control audit for the accessibility tree (#240): every control a
 * person or an accessibility client can reach must have an accessible name and
 * a stable `data-testid`. Names are computed by jest-dom's
 * `toHaveAccessibleName` (dom-accessibility-api), the same algorithm
 * Testing Library's `getByRole(…, { name })` uses.
 *
 * A `<summary>` must also name itself with `aria-label`: WebKit's
 * accessibility tree (the macOS app) can expose the native disclosure with no
 * name even when the summary has text, which is how #240 was found.
 */
import { expect } from "vitest";

/** Native controls, ARIA widget roles and anything made focusable by hand. */
const INTERACTIVE = [
  "button",
  "a[href]",
  "input:not([type=hidden])",
  "select",
  "textarea",
  "summary",
  "[contenteditable]:not([contenteditable=false])",
  "[tabindex]:not([tabindex='-1'])",
  ...["button", "link", "checkbox", "radio", "switch", "textbox", "combobox", "searchbox", "slider", "spinbutton", "tab", "menuitem", "menuitemcheckbox", "menuitemradio", "option", "treeitem"].map((r) => `[role=${r}]`),
].join(",");

export interface UnnamedControl {
  html: string;
  missing: ("name" | "testid")[];
}

function hasName(el: Element): boolean {
  try {
    expect(el).toHaveAccessibleName();
    return true;
  } catch {
    return false;
  }
}

/** A control's test id may sit on the control itself or on its own `<label>` wrapper. */
function hasTestId(el: Element): boolean {
  return el.hasAttribute("data-testid") || (el.closest("label")?.hasAttribute("data-testid") ?? false);
}

function snippet(el: Element): string {
  const attrs = [...el.attributes]
    .filter((a) => !["class", "style"].includes(a.name) && !a.name.startsWith("data-") && !a.value.startsWith("bits-"))
    .map((a) => `${a.name}="${a.value}"`)
    .join(" ");
  const text = (el.textContent ?? "").replace(/\s+/g, " ").trim().slice(0, 60);
  return `<${el.tagName.toLowerCase()}${attrs ? ` ${attrs}` : ""}>${text}`;
}

export interface AuditResult {
  /** Reachable interactive elements looked at; an audit that saw none proves nothing. */
  inspected: number;
  /** Those that lack a name or a test id. */
  problems: UnnamedControl[];
}

/** Fast structural control count for settle polling (no `getComputedStyle` or accessible-name pass). */
export function countControls(root: ParentNode = document.body): number {
  let inspected = 0;
  for (const el of root.querySelectorAll(INTERACTIVE)) {
    if (el.closest("[hidden], [aria-hidden='true']") === null) inspected += 1;
  }
  return inspected;
}

function isNodeSubtreeInaccessible(element: Element): boolean {
  if ((element as HTMLElement).hidden === true || element.getAttribute("aria-hidden") === "true") return true;
  const view = element.ownerDocument.defaultView;
  return view ? view.getComputedStyle(element).display === "none" : false;
}

/** Matches `@testing-library/dom`'s `isInaccessible` while caching ancestor subtree checks per audit pass. */
function isElementInaccessible(element: Element, isSubtreeHidden: (node: Element) => boolean): boolean {
  const view = element.ownerDocument.defaultView;
  if (view && view.getComputedStyle(element).visibility === "hidden") return true;
  let current: Element | null = element;
  while (current) {
    if (isSubtreeHidden(current)) return true;
    current = current.parentElement;
  }
  return false;
}

/** Audit every reachable interactive element under `root` for a name and a test id. */
export function auditControls(root: ParentNode = document.body, opts: { testIds?: boolean } = {}): AuditResult {
  const problems: UnnamedControl[] = [];
  let inspected = 0;
  const subtreeCache = new WeakMap<Element, boolean>();
  const cachedSubtree = (node: Element): boolean => {
    let hidden = subtreeCache.get(node);
    if (hidden === undefined) {
      hidden = isNodeSubtreeInaccessible(node);
      subtreeCache.set(node, hidden);
    }
    return hidden;
  };
  for (const el of root.querySelectorAll(INTERACTIVE)) {
    if (el.closest("[hidden], [aria-hidden='true']") !== null) continue;
    if (isElementInaccessible(el, cachedSubtree)) continue;
    inspected += 1;
    const missing: UnnamedControl["missing"] = [];
    if (!hasName(el) || (el.tagName === "SUMMARY" && !el.getAttribute("aria-label")?.trim() && !el.hasAttribute("aria-labelledby"))) missing.push("name");
    if (opts.testIds !== false && !hasTestId(el)) missing.push("testid");
    if (missing.length) problems.push({ html: snippet(el), missing });
  }
  return { inspected, problems };
}
