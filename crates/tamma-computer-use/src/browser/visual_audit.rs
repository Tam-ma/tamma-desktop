//! Structured in-page visual UI audit evaluated inside a headless browser session.
//!
//! Checks:
//! - broken layout (overflow, overlap, off-screen elements, zero-size or invisible interactive elements,
//!   elements marked `hidden` that a CSS `display` rule still shows),
//!   explicitly excluding intentional accessibility/CSS patterns (`.sr-only` / visually hidden,
//!   focus-revealed skip links, `text-overflow: ellipsis` / line-clamp truncation, `aria-hidden` / `inert`);
//! - broken links (empty/invalid href, missing fragment anchors, bounded same-origin loopback HTTP >= 400);
//! - broken images (`!complete || naturalWidth === 0`, skipping unloaded below-the-fold `loading="lazy"` images);
//! - WCAG AA contrast where solid foreground and background colors can be measured.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{CuError, Result};

/// One layout defect observed on the rendered page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutIssue {
    /// `"overflow"` | `"overlap"` | `"offscreen"` | `"zero_size_interactive"` | `"invisible_interactive"`
    /// | `"hidden_shown"` (marked `hidden` but a CSS `display` rule still shows it).
    pub kind: String,
    pub selector: String,
    pub detail: String,
}

/// One broken image observed on the rendered page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenImage {
    pub selector: String,
    pub src: String,
    pub reason: String,
}

/// One broken link observed on the rendered page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenLink {
    pub selector: String,
    pub href: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

/// One measurable WCAG AA contrast failure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContrastIssue {
    pub selector: String,
    pub ratio: f64,
    pub required: f64,
    pub large_text: bool,
    pub foreground: String,
    pub background: String,
    pub sample: String,
}

/// Full in-page DOM/layout/links/images/contrast audit returned by [`VISUAL_AUDIT_SCRIPT`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageVisualAudit {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub viewport_width: f64,
    #[serde(default)]
    pub viewport_height: f64,
    #[serde(default)]
    pub scroll_width: f64,
    #[serde(default)]
    pub scroll_height: f64,
    #[serde(default)]
    pub layout_issues: Vec<LayoutIssue>,
    #[serde(default)]
    pub broken_images: Vec<BrokenImage>,
    #[serde(default)]
    pub broken_links: Vec<BrokenLink>,
    #[serde(default)]
    pub contrast_issues: Vec<ContrastIssue>,
    #[serde(default)]
    pub contrast_measured_count: u32,
}

/// Parses the JSON output of [`VISUAL_AUDIT_SCRIPT`].
pub fn parse_page_audit(value: Value) -> Result<PageVisualAudit> {
    serde_json::from_value(value)
        .map_err(|e| CuError::internal(format!("invalid visual audit result: {e}")))
}

/// Returns the visual-audit JavaScript expression with HTTP same-origin link probing
/// enabled (`probe_links = true`) or disabled (`probe_links = false`, keeping layout,
/// images, static link syntax/anchor checks, and WCAG AA contrast while avoiding repeated
/// GET requests with session cookies across interactive flow turns).
pub fn visual_audit_script(probe_links: bool) -> std::borrow::Cow<'static, str> {
    if probe_links {
        std::borrow::Cow::Borrowed(VISUAL_AUDIT_SCRIPT)
    } else {
        std::borrow::Cow::Owned(VISUAL_AUDIT_SCRIPT.replacen(
            "const MAX_LINK_CHECKS = 20;",
            "const MAX_LINK_CHECKS = 0;",
            1,
        ))
    }
}

/// Async JavaScript audit expression evaluated in the headless page (`awaitPromise: true`).
///
/// Link checks are strictly same-origin loopback only, capped by count (20), concurrency (4),
/// per-request timeout (3s), and total budget (8s).
pub const VISUAL_AUDIT_SCRIPT: &str = r##"(async () => {
  const MAX_FINDINGS = 30;
  const MAX_LINK_CHECKS = 20;
  const LINK_CONCURRENCY = 4;
  const LINK_TIMEOUT_MS = 3000;
  const LINK_BUDGET_MS = 8000;

  const vw = window.innerWidth || document.documentElement.clientWidth || 0;
  const vh = window.innerHeight || document.documentElement.clientHeight || 0;
  const sw = document.documentElement.scrollWidth || 0;
  const sh = document.documentElement.scrollHeight || 0;

  const describeEl = (el) => {
    if (!el || !el.tagName) return 'unknown';
    let s = el.tagName.toLowerCase();
    if (el.id) s += '#' + el.id;
    const cls = typeof el.className === 'string'
      ? el.className.trim().split(/\s+/).filter(Boolean).slice(0, 2).join('.')
      : '';
    if (cls) s += '.' + cls;
    return s;
  };

  const isDisplayed = (el) => {
    let cur = el;
    while (cur && cur.nodeType === 1) {
      if (
        cur.hasAttribute('hidden') ||
        cur.hasAttribute('inert') ||
        cur.getAttribute('aria-hidden') === 'true'
      ) {
        return false;
      }
      const st = window.getComputedStyle(cur);
      if (st.display === 'none') return false;
      cur = cur.parentElement;
    }
    return true;
  };

  const SR_ONLY_CLASS_RE = /(?:^|\s)(?:sr-only|visually-hidden|visuallyhidden|screen-reader-text|screen-reader-only|u-sr-only)(?:\s|$)/i;

  const isVisuallyHiddenSelf = (el, st, r) => {
    if (!el || el.nodeType !== 1) return false;
    const clip = (st.clip || '').replace(/\s+/g, '');
    if (clip === 'rect(0px,0px,0px,0px)' || clip === 'rect(0,0,0,0)' || clip === 'rect(1px,1px,1px,1px)') {
      return true;
    }
    if (st.clipPath && /inset\(\s*50%/i.test(st.clipPath)) {
      return true;
    }
    const clipped = st.overflow === 'hidden' || st.overflow === 'clip'
      || st.overflowX === 'hidden' || st.overflowX === 'clip';
    if (
      r.width <= 1.5 &&
      r.height <= 1.5 &&
      clipped &&
      (st.position === 'absolute' || st.position === 'fixed')
    ) {
      return true;
    }
    const cls = typeof el.className === 'string' ? el.className : '';
    if (SR_ONLY_CLASS_RE.test(cls) && (clipped || r.width <= 2 || r.height <= 2 || r.left < -100 || r.top < -100)) {
      return true;
    }
    return false;
  };

  const isVisuallyHidden = (el) => {
    let cur = el;
    while (cur && cur.nodeType === 1 && cur !== document.body && cur !== document.documentElement) {
      const st = window.getComputedStyle(cur);
      const r = cur.getBoundingClientRect();
      if (isVisuallyHiddenSelf(cur, st, r)) return true;
      cur = cur.parentElement;
    }
    return false;
  };

  const skipLinkCache = new WeakMap();
  const isFocusRevealedSkipLink = (el) => {
    if (skipLinkCache.has(el)) return skipLinkCache.get(el);
    let result = false;
    if (el && el.nodeType === 1) {
      const tag = el.tagName ? el.tagName.toLowerCase() : '';
      const href = (el.getAttribute('href') || '').trim();
      // Only fragment links (`a[href^="#"]`) can be skip links; never call `.focus()` on
      // arbitrary off-screen controls during the audit.
      if (tag === 'a' && href.startsWith('#')) {
        const st = window.getComputedStyle(el);
        const r = el.getBoundingClientRect();
        const positioned = st.position === 'absolute' || st.position === 'fixed';
        const offTopOrLeft = r.left < -1 || r.bottom < 0;
        const isTinyOrHidden = r.width <= 2 || r.height <= 2 || isVisuallyHiddenSelf(el, st, r);
        const text = (el.textContent || el.getAttribute('aria-label') || '').trim();
        const ident = `${el.id || ''} ${typeof el.className === 'string' ? el.className : ''} ${text}`;
        if (/\bskip\b|jump\s+to/i.test(ident) && (positioned || offTopOrLeft || isTinyOrHidden)) {
          result = true;
        } else if ((positioned && offTopOrLeft) || isTinyOrHidden) {
          // For an unlabeled fragment skip link, verify it reveals on focus and restore focus.
          if (typeof el.focus === 'function') {
            const prevActive = document.activeElement;
            try {
              el.focus({ preventScroll: true });
              const fr = el.getBoundingClientRect();
              const fst = window.getComputedStyle(el);
              if (
                fr.width > 2 &&
                fr.height > 2 &&
                fr.left >= -1 &&
                fr.top >= -1 &&
                (vw === 0 || fr.right <= vw + 2) &&
                fst.visibility !== 'hidden' &&
                parseFloat(fst.opacity) > 0
              ) {
                result = true;
              }
            } catch (_e) {
              // ignore non-focusable
            } finally {
              try { el.blur(); } catch (_e) {}
              if (prevActive && prevActive !== el && typeof prevActive.focus === 'function') {
                try { prevActive.focus({ preventScroll: true }); } catch (_e) {}
              }
            }
          }
        }
      }
    }
    skipLinkCache.set(el, result);
    return result;
  };

  const isIntentionalTruncation = (el, st) => {
    if (st.textOverflow === 'ellipsis') return true;
    const clamp = st.webkitLineClamp || st.lineClamp;
    if (clamp && clamp !== 'none' && clamp !== '0') return true;
    const cls = typeof el.className === 'string' ? el.className : '';
    if (/(?:^|\s)(?:truncate|text-truncate|line-clamp-\d+)(?:\s|$)/.test(cls)) return true;
    return false;
  };

  // Exempt an element from horizontal offscreen checks ONLY when it lies inside a true
  // scrollable container (`overflow-x: auto|scroll`) whose own box is visible in the viewport
  // AND the element falls within the container's scrollable content range (not negative/escaped).
  const isInsideVisibleScrollContainer = (el, r) => {
    let cur = el.parentElement;
    while (cur && cur !== document.body && cur !== document.documentElement) {
      const st = window.getComputedStyle(cur);
      const isScrollX = st.overflowX === 'auto' || st.overflowX === 'scroll';
      if (isScrollX && cur.scrollWidth > cur.clientWidth + 1) {
        const cr = cur.getBoundingClientRect();
        const containerVisible =
          cr.width > 0 &&
          cr.height > 0 &&
          cr.left >= -2 &&
          (vw === 0 || cr.right <= vw + 2) &&
          cr.bottom > 0 &&
          (vh === 0 || cr.top < vh);
        if (containerVisible) {
          const contentLeft = cr.left - cur.scrollLeft;
          const contentRight = contentLeft + cur.scrollWidth;
          const withinScrollX = r.left >= contentLeft - 2 && r.right <= contentRight + 2;
          const isScrollY = st.overflowY === 'auto' || st.overflowY === 'scroll';
          const withinY = isScrollY
            ? r.top >= cr.top - cur.scrollTop - 2 && r.bottom <= cr.top - cur.scrollTop + cur.scrollHeight + 2
            : r.bottom > cr.top && r.top < cr.bottom;
          if (withinScrollX && withinY) {
            return true;
          }
        }
      }
      cur = cur.parentElement;
    }
    return false;
  };

  const layoutIssues = [];
  const pushLayout = (kind, selector, detail) => {
    if (layoutIssues.length < MAX_FINDINGS) {
      layoutIssues.push({ kind, selector, detail });
    }
  };

  // 1a. Document-level horizontal overflow.
  if (vw > 0 && sw > vw + 1) {
    pushLayout('overflow', 'html', `page horizontal overflow (${Math.round(sw)}px > viewport ${Math.round(vw)}px)`);
  }

  // 1a2. An element marked `hidden` that a style rule still shows: an author `display` rule
  // (`label { display: block }`) beats the browser's own `[hidden] { display: none }`.
  for (const el of Array.from(document.querySelectorAll('body [hidden]')).slice(0, 200)) {
    if ((el.getAttribute('hidden') || '').toLowerCase() === 'until-found') continue;
    if (el.parentElement && !isDisplayed(el.parentElement)) continue;
    const st = window.getComputedStyle(el);
    if (st.display === 'none' || st.visibility === 'hidden' || parseFloat(st.opacity) === 0) continue;
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) continue;
    pushLayout('hidden_shown', describeEl(el), `element is marked hidden but still shown (display=${st.display}): a CSS display rule overrides the hidden attribute`);
  }

  // 1b. Zero-size or invisible interactive elements & off-screen checks.
  const interactiveSelector = 'a[href], button, input:not([type="hidden"]), select, textarea, [role="button"], [role="link"], [tabindex]:not([tabindex="-1"])';
  const interactiveEls = Array.from(document.querySelectorAll(interactiveSelector));
  const visibleInteractive = [];

  for (const el of interactiveEls) {
    if (!isDisplayed(el)) continue;
    if (el.disabled || el.getAttribute('aria-disabled') === 'true') continue;
    if (isVisuallyHidden(el) || isFocusRevealedSkipLink(el)) continue;
    const st = window.getComputedStyle(el);
    const r = el.getBoundingClientRect();
    const sel = describeEl(el);
    if (r.width <= 0.5 || r.height <= 0.5) {
      pushLayout('zero_size_interactive', sel, `interactive element has zero size (${Math.round(r.width)}x${Math.round(r.height)})`);
      continue;
    }
    if (st.visibility === 'hidden' || st.visibility === 'collapse' || parseFloat(st.opacity) === 0) {
      pushLayout('invisible_interactive', sel, `interactive element is invisible (visibility=${st.visibility}, opacity=${st.opacity})`);
      continue;
    }
    if (vw > 0 && (r.right > vw + 1 || r.left < -1) && !isInsideVisibleScrollContainer(el, r)) {
      pushLayout('offscreen', sel, `interactive element extends outside viewport horizontally (left=${Math.round(r.left)}, right=${Math.round(r.right)}, viewport=${Math.round(vw)})`);
    } else if (window.scrollY === 0 && r.bottom < 0 && !isInsideVisibleScrollContainer(el, r)) {
      pushLayout('offscreen', sel, `interactive element is above the viewport (bottom=${Math.round(r.bottom)})`);
    }
    visibleInteractive.push({ el, sel, r, z: parseInt(st.zIndex, 10) || 0, pe: st.pointerEvents });
  }

  // 1c. Non-interactive visible block/text elements extending off-screen or overflowing containers.
  const allEls = Array.from(document.querySelectorAll('body *')).slice(0, 600);
  for (const el of allEls) {
    if (!isDisplayed(el)) continue;
    if (isVisuallyHidden(el) || isFocusRevealedSkipLink(el)) continue;
    const st = window.getComputedStyle(el);
    if (st.visibility === 'hidden' || parseFloat(st.opacity) === 0) continue;
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) continue;
    if (vw > 0 && (r.right > vw + 2 || r.left < -2) && !isInsideVisibleScrollContainer(el, r)) {
      const sel = describeEl(el);
      if (!layoutIssues.some((x) => x.kind === 'offscreen' && x.selector === sel)) {
        pushLayout('offscreen', sel, `element extends outside viewport (left=${Math.round(r.left)}, right=${Math.round(r.right)}, viewport=${Math.round(vw)})`);
      }
    }
    if (
      !isIntentionalTruncation(el, st) &&
      el.clientWidth > 0 &&
      el.scrollWidth > el.clientWidth + 2 &&
      (st.overflowX === 'hidden' || st.overflowX === 'clip')
    ) {
      pushLayout('overflow', describeEl(el), `clipped horizontal overflow (${Math.round(el.scrollWidth)}px > ${Math.round(el.clientWidth)}px)`);
    }
  }

  // 1d. Overlap detection among visible interactive elements (excluding ancestor/descendant pairs).
  const checkPairs = visibleInteractive.slice(0, 120);
  for (let i = 0; i < checkPairs.length; i++) {
    for (let j = i + 1; j < checkPairs.length; j++) {
      const a = checkPairs[i];
      const b = checkPairs[j];
      if (a.pe === 'none' || b.pe === 'none') continue;
      if (a.el.contains(b.el) || b.el.contains(a.el)) continue;
      const ox = Math.min(a.r.right, b.r.right) - Math.max(a.r.left, b.r.left);
      const oy = Math.min(a.r.bottom, b.r.bottom) - Math.max(a.r.top, b.r.top);
      if (ox > 4 && oy > 4) {
        const area = ox * oy;
        const minArea = Math.min(a.r.width * a.r.height, b.r.width * b.r.height);
        if (minArea > 0 && area / minArea > 0.15) {
          pushLayout('overlap', `${a.sel} <> ${b.sel}`, `elements overlap by ${Math.round(ox)}x${Math.round(oy)}px`);
        }
      }
    }
  }

  // 2. Broken images (skip unloaded below-the-fold lazy images).
  const brokenImages = [];
  for (const img of Array.from(document.querySelectorAll('img')).slice(0, 200)) {
    if (!isDisplayed(img) || isVisuallyHidden(img)) continue;
    const src = img.getAttribute('src') || '';
    const r = img.getBoundingClientRect();
    const isLazyOffscreen =
      (img.loading === 'lazy' || (img.getAttribute('loading') || '').toLowerCase() === 'lazy') &&
      !img.complete &&
      vh > 0 &&
      r.top > vh;
    if (isLazyOffscreen) continue;
    if (!src.trim()) {
      brokenImages.push({ selector: describeEl(img), src: '', reason: 'image has empty src' });
    } else if (!img.complete || img.naturalWidth === 0) {
      brokenImages.push({ selector: describeEl(img), src, reason: 'image failed to load (naturalWidth=0)' });
    }
    if (brokenImages.length >= MAX_FINDINGS) break;
  }

  // 3. Broken links (empty, invalid, missing anchors, and bounded same-origin loopback checks).
  const brokenLinks = [];
  const origin = window.location.origin;
  const isLoopbackOrigin = /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])(:\d+)?$/i.test(origin);
  const fetchQueue = [];
  const queuedUrls = new Set();

  for (const a of Array.from(document.querySelectorAll('a')).slice(0, 100)) {
    if (!isDisplayed(a)) continue;
    const rawHref = a.getAttribute('href');
    if (rawHref === null) continue;
    const trimmed = rawHref.trim();
    const sel = describeEl(a);
    if (!trimmed) {
      brokenLinks.push({ selector: sel, href: '', reason: 'link has empty href' });
    } else if (trimmed.startsWith('#')) {
      const targetId = trimmed.slice(1);
      if (targetId && !document.getElementById(targetId) && !document.querySelector(`[name="${CSS.escape(targetId)}"]`)) {
        brokenLinks.push({ selector: sel, href: trimmed, reason: `missing in-page anchor ${trimmed}` });
      }
    } else if (/^javascript:/i.test(trimmed)) {
      brokenLinks.push({ selector: sel, href: trimmed, reason: 'javascript: placeholder href' });
    } else if (isLoopbackOrigin && queuedUrls.size < MAX_LINK_CHECKS) {
      try {
        const resolved = new URL(trimmed, window.location.href);
        if (resolved.origin === origin && (resolved.protocol === 'http:' || resolved.protocol === 'https:')) {
          const checkUrl = resolved.origin + resolved.pathname + resolved.search;
          if (!queuedUrls.has(checkUrl)) {
            queuedUrls.add(checkUrl);
            fetchQueue.push({ checkUrl, items: [{ sel, href: trimmed }] });
          } else {
            const entry = fetchQueue.find((q) => q.checkUrl === checkUrl);
            if (entry) entry.items.push({ sel, href: trimmed });
          }
        }
      } catch (_e) {
        brokenLinks.push({ selector: sel, href: trimmed, reason: 'malformed link URL' });
      }
    }
    if (brokenLinks.length >= MAX_FINDINGS) break;
  }

  if (fetchQueue.length > 0 && brokenLinks.length < MAX_FINDINGS) {
    const budgetDeadline = Date.now() + LINK_BUDGET_MS;
    const timedFetch = async (url, method) => {
      const ctrl = new AbortController();
      const timer = setTimeout(() => ctrl.abort(), LINK_TIMEOUT_MS);
      try {
        return await fetch(url, { method, credentials: 'same-origin', signal: ctrl.signal });
      } finally {
        clearTimeout(timer);
      }
    };
    let cursor = 0;
    const worker = async () => {
      while (cursor < fetchQueue.length && Date.now() < budgetDeadline && brokenLinks.length < MAX_FINDINGS) {
        const job = fetchQueue[cursor++];
        let status = 0;
        let timedOut = false;
        try {
          // Probe same-origin links with GET (matching real anchor navigation and avoiding
          // false 404/405 responses + console errors on GET-only routes), cancelling the body
          // immediately after headers arrive so large downloads are never buffered.
          const resp = await timedFetch(job.checkUrl, 'GET');
          try {
            if (resp.body && typeof resp.body.cancel === 'function') {
              await resp.body.cancel();
            }
          } catch (_e) {}
          status = resp.status;
        } catch (err) {
          timedOut = err && err.name === 'AbortError';
          status = 0;
        }
        if (status === 0 || status >= 400) {
          for (const item of job.items) {
            if (brokenLinks.length >= MAX_FINDINGS) break;
            brokenLinks.push({
              selector: item.sel,
              href: item.href,
              reason: timedOut
                ? 'link request timed out'
                : status === 0
                  ? 'link request failed'
                  : `link returned HTTP ${status}`,
              status: status > 0 ? status : null,
            });
          }
        }
      }
    };
    const workers = [];
    const count = Math.min(LINK_CONCURRENCY, fetchQueue.length);
    for (let i = 0; i < count; i++) workers.push(worker());
    await Promise.all(workers);
  }

  // 4. WCAG AA contrast where foreground and solid background can be measured.
  const parseRgba = (s) => {
    if (!s) return null;
    const m = s.match(/rgba?\(\s*([\d.]+)\s*[,\s]\s*([\d.]+)\s*[,\s]\s*([\d.]+)(?:\s*[,\/]\s*([\d.]+))?\s*\)/i);
    if (!m) return null;
    return {
      r: Math.max(0, Math.min(255, parseFloat(m[1]))),
      g: Math.max(0, Math.min(255, parseFloat(m[2]))),
      b: Math.max(0, Math.min(255, parseFloat(m[3]))),
      a: m[4] === undefined ? 1 : Math.max(0, Math.min(1, parseFloat(m[4]))),
    };
  };
  const composite = (fg, bg) => {
    const a = fg.a + bg.a * (1 - fg.a);
    if (a <= 0) return { r: 255, g: 255, b: 255, a: 1 };
    return {
      r: (fg.r * fg.a + bg.r * bg.a * (1 - fg.a)) / a,
      g: (fg.g * fg.a + bg.g * bg.a * (1 - fg.a)) / a,
      b: (fg.b * fg.a + bg.b * bg.a * (1 - fg.a)) / a,
      a,
    };
  };
  const relLum = (c) => {
    const lin = (v) => {
      const s = v / 255;
      return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
    };
    return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
  };
  const resolveBg = (el) => {
    const layers = [];
    let cur = el;
    while (cur && cur.nodeType === 1) {
      const st = window.getComputedStyle(cur);
      if (st.backgroundImage && st.backgroundImage !== 'none') return null;
      const c = parseRgba(st.backgroundColor);
      if (c && c.a > 0) layers.push(c);
      if (c && c.a >= 0.999) break;
      cur = cur.parentElement;
    }
    let bg = { r: 255, g: 255, b: 255, a: 1 };
    for (let i = layers.length - 1; i >= 0; i--) {
      bg = composite(layers[i], bg);
    }
    return bg;
  };
  const fmtRgb = (c) => `rgb(${Math.round(c.r)}, ${Math.round(c.g)}, ${Math.round(c.b)})`;

  const contrastIssues = [];
  let contrastMeasuredCount = 0;
  for (const el of allEls) {
    if (!isDisplayed(el) || isVisuallyHidden(el) || isFocusRevealedSkipLink(el)) continue;
    const directText = Array.from(el.childNodes)
      .filter((n) => n.nodeType === 3)
      .map((n) => n.textContent || '')
      .join(' ')
      .trim();
    if (!directText) continue;
    const st = window.getComputedStyle(el);
    if (st.visibility === 'hidden' || parseFloat(st.opacity) === 0) continue;
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) continue;
    const bg = resolveBg(el);
    const fgRaw = parseRgba(st.color);
    if (!bg || !fgRaw) continue;
    const fg = composite({ ...fgRaw, a: fgRaw.a * parseFloat(st.opacity || '1') }, bg);
    const l1 = relLum(fg);
    const l2 = relLum(bg);
    const ratio = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
    const fontSize = parseFloat(st.fontSize) || 16;
    const weight = parseInt(st.fontWeight, 10) || (st.fontWeight === 'bold' ? 700 : 400);
    const largeText = fontSize >= 24 || (fontSize >= 18.66 && weight >= 700);
    const required = largeText ? 3.0 : 4.5;
    contrastMeasuredCount += 1;
    if (ratio < required - 0.05 && contrastIssues.length < MAX_FINDINGS) {
      contrastIssues.push({
        selector: describeEl(el),
        ratio: Math.round(ratio * 100) / 100,
        required,
        large_text: largeText,
        foreground: fmtRgb(fg),
        background: fmtRgb(bg),
        sample: directText.slice(0, 48),
      });
    }
  }

  return {
    title: document.title || '',
    viewport_width: vw,
    viewport_height: vh,
    scroll_width: sw,
    scroll_height: sh,
    layout_issues: layoutIssues,
    broken_images: brokenImages,
    broken_links: brokenLinks,
    contrast_issues: contrastIssues,
    contrast_measured_count: contrastMeasuredCount,
  };
})()"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_probe_uses_get_and_cancels_body_instead_of_head() {
        assert!(
            VISUAL_AUDIT_SCRIPT.contains("timedFetch(job.checkUrl, 'GET')"),
            "same-origin link probe must use GET so GET-only routes do not emit bogus HEAD 404s"
        );
        assert!(
            VISUAL_AUDIT_SCRIPT.contains("resp.body.cancel()"),
            "link probe should cancel body stream after headers arrive"
        );
        assert!(
            !VISUAL_AUDIT_SCRIPT.contains("timedFetch(job.checkUrl, 'HEAD')"),
            "link probe must not send HEAD"
        );
    }

    #[test]
    fn visual_audit_script_can_disable_http_link_probes() {
        let with_probes = visual_audit_script(true);
        assert!(with_probes.contains("const MAX_LINK_CHECKS = 20;"));

        let without_probes = visual_audit_script(false);
        assert!(without_probes.contains("const MAX_LINK_CHECKS = 0;"));
        assert!(!without_probes.contains("const MAX_LINK_CHECKS = 20;"));
        // Layout, images, static link syntax, and contrast checks remain intact.
        assert!(without_probes.contains("brokenLinks.push"));
        assert!(without_probes.contains("contrastIssues.push"));
    }
}
