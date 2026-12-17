//! The browser backend contract. The daemon never owns WebView or CDP handles itself: the
//! Desktop user-session broker implements these backends and the daemon brokers admission.
//! Backends report unsupported operations honestly instead of approximating them.

use std::fmt::Debug;

use serde::{Deserialize, Serialize};

use super::profile::ProfileHandle;
use crate::error::{CuError, Result};

/// Where a preview session renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    /// Native child WebView (`wry`) inside the Browser split pane.
    WryChild,
    /// Dedicated headless Chromium / Chrome instance with an ephemeral profile (never a visible window or tab).
    HeadlessChromium,
    /// An external Chromium debug profile over a local CDP endpoint.
    CdpChromium,
    /// A tab-scoped extension bridge in an existing browser profile.
    ExtensionTab,
    /// Safari through WebDriver mode.
    SafariWebdriver,
}

impl BackendKind {
    pub const ALL: [BackendKind; 5] = [
        BackendKind::WryChild,
        BackendKind::HeadlessChromium,
        BackendKind::CdpChromium,
        BackendKind::ExtensionTab,
        BackendKind::SafariWebdriver,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            BackendKind::WryChild => "wry_child",
            BackendKind::HeadlessChromium => "headless_chromium",
            BackendKind::CdpChromium => "cdp_chromium",
            BackendKind::ExtensionTab => "extension_tab",
            BackendKind::SafariWebdriver => "safari_webdriver",
        }
    }

    /// External backends attach to a tab the person already has open.
    pub fn is_external(self) -> bool {
        !matches!(self, BackendKind::WryChild | BackendKind::HeadlessChromium)
    }

    /// Headless backends never create a visible window or hidden visible browser tab.
    pub fn is_headless(self) -> bool {
        matches!(self, BackendKind::HeadlessChromium)
    }
}

/// `preview_*` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewOp {
    Navigate,
    Snapshot,
    Click,
    Type,
    Select,
    Screenshot,
    Console,
    Network,
    Viewport,
    Appearance,
    Recording,
}

impl PreviewOp {
    pub const ALL: [PreviewOp; 11] = [
        PreviewOp::Navigate,
        PreviewOp::Snapshot,
        PreviewOp::Click,
        PreviewOp::Type,
        PreviewOp::Select,
        PreviewOp::Screenshot,
        PreviewOp::Console,
        PreviewOp::Network,
        PreviewOp::Viewport,
        PreviewOp::Appearance,
        PreviewOp::Recording,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            PreviewOp::Navigate => "navigate",
            PreviewOp::Snapshot => "snapshot",
            PreviewOp::Click => "click",
            PreviewOp::Type => "type",
            PreviewOp::Select => "select",
            PreviewOp::Screenshot => "screenshot",
            PreviewOp::Console => "console",
            PreviewOp::Network => "network",
            PreviewOp::Viewport => "viewport",
            PreviewOp::Appearance => "appearance",
            PreviewOp::Recording => "recording",
        }
    }

    /// Operations that change page state.
    pub fn is_mutating(self) -> bool {
        matches!(
            self,
            PreviewOp::Navigate | PreviewOp::Click | PreviewOp::Type | PreviewOp::Select
        )
    }
}

/// Passkey reuse depends on OS credential mediation and site support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasskeySupport {
    OsMediated,
    Unsupported,
    Unknown,
}

/// Capability discovery result for one backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackendCapabilities {
    pub backend: BackendKind,
    pub available: bool,
    pub headless: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub supported: Vec<PreviewOp>,
    pub persistent_profiles: bool,
    pub passkeys: PasskeySupport,
}

impl BackendCapabilities {
    pub fn supports(&self, op: PreviewOp) -> bool {
        self.available && self.supported.contains(&op)
    }

    pub fn unsupported(&self) -> Vec<PreviewOp> {
        PreviewOp::ALL
            .into_iter()
            .filter(|op| !self.supported.contains(op))
            .collect()
    }
}

/// The current document in a tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocumentInfo {
    pub url: String,
    /// Changes on navigation and on document replacement (same URL included).
    pub document_id: String,
    /// `scheme://host[:port]`, or `null` for opaque origins.
    pub origin: String,
    /// CDP top-level document loader identity (`frame.loaderId`), when provided by the backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loader_id: Option<String>,
}

/// Snapshot of `<link rel~="icon">` URLs declared in the current document, tied to its loader id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DeclaredIconsSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loader_id: Option<String>,
    pub urls: Vec<String>,
}

/// Isolated CDP world name used for declared `<link rel~="icon">` observation and readback.
pub const DECLARED_ICONS_WORLD_NAME: &str = "tamma-icon-check";

/// Maximum distinct `http(s)` declared icon URLs retained per document loader before failing closed.
pub const MAX_DECLARED_ICONS_PER_LOADER: usize = 128;

/// Maximum cumulative UTF-8 bytes of declared icon URLs retained per document loader before failing closed.
pub const MAX_DECLARED_ICONS_BYTES_PER_LOADER: usize = 16 * 1024;

/// JavaScript expression reading `<link rel~="icon">` hrefs using native DOM prototype methods
/// only (evaluated in an isolated world so page scripts or `<form><input name="matches">`
/// DOM clobbering cannot interfere with or hide declared icons).
pub const DECLARED_ICONS_JS: &str = r#"(() => {
    const out = [];
    const seen = new Set();
    const HTML_NS = 'http://www.w3.org/1999/xhtml';
    const links = Document.prototype.querySelectorAll.call(document, 'link[rel~="icon" i]');
    for (let i = 0; i < links.length; i++) {
        const el = links[i];
        if (el.namespaceURI !== HTML_NS || el.localName !== 'link') continue;
        if (!Element.prototype.matches.call(el, 'link[rel~="icon" i]')) continue;
        const raw = Element.prototype.getAttribute.call(el, 'href');
        if (!raw) continue;
        const trimmed = String.prototype.trim.call(raw);
        if (!trimmed) continue;
        try {
            const parsed = new URL(trimmed, document.baseURI);
            if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') continue;
            const resolved = parsed.href;
            if (!seen.has(resolved)) {
                seen.add(resolved);
                out.push(resolved);
            }
        } catch (_) {}
    }
    return out;
})()"#;

/// Pre-document isolated-world observer installed via `Page.addScriptToEvaluateOnNewDocument`
/// in [`DECLARED_ICONS_WORLD_NAME`]. Reconstructs per-element `(rel, href)` and `<base href>`
/// states in exact mutation order via reverse playback across each `MutationObserver` batch
/// (plus `DOMContentLoaded` and `load`), using only isolated-world native prototypes so
/// main-world scripts and DOM clobbering cannot interfere. Any internal error, ambiguous
/// multi-`<base>` history, or count/byte cap overflow marks the observer `failed` so readback
/// fails closed.
pub const DECLARED_ICONS_OBSERVER_JS: &str = r#"(() => {
    try {
        if (window !== window.top) return;
        const MAX_URLS = 128;
        const MAX_BYTES = 16384;
        const qsa = Document.prototype.querySelectorAll;
        const elQsa = Element.prototype.querySelectorAll;
        const getAttr = Element.prototype.getAttribute;
        const trim = String.prototype.trim;
        const toLower = String.prototype.toLowerCase;
        const split = String.prototype.split;
        const docUrlDesc = Object.getOwnPropertyDescriptor(Document.prototype, 'URL');
        const docUrlGet = docUrlDesc && docUrlDesc.get;
        const baseUriDesc = Object.getOwnPropertyDescriptor(Node.prototype, 'baseURI');
        const baseUriGet = baseUriDesc && baseUriDesc.get;
        const localNameDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'localName');
        const localNameGet = localNameDesc && localNameDesc.get;
        const nsUriDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'namespaceURI');
        const nsUriGet = nsUriDesc && nsUriDesc.get;
        const shadowRootDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'shadowRoot');
        const shadowRootGet = shadowRootDesc && shadowRootDesc.get;
        const srHostDesc =
            typeof ShadowRoot === 'function'
                ? Object.getOwnPropertyDescriptor(ShadowRoot.prototype, 'host')
                : null;
        const srHostGet = srHostDesc && srHostDesc.get;
        const srQsa =
            typeof ShadowRoot === 'function' ? ShadowRoot.prototype.querySelectorAll : null;
        const HTML_NS = 'http://www.w3.org/1999/xhtml';
        const nodeTypeDesc = Object.getOwnPropertyDescriptor(Node.prototype, 'nodeType');
        const nodeTypeGet = nodeTypeDesc && nodeTypeDesc.get;
        const isConnDesc = Object.getOwnPropertyDescriptor(Node.prototype, 'isConnected');
        const isConnGet = isConnDesc && isConnDesc.get;
        const parentNodeDesc = Object.getOwnPropertyDescriptor(Node.prototype, 'parentNode');
        const parentNodeGet = parentNodeDesc && parentNodeDesc.get;
        const cmpPos = Node.prototype.compareDocumentPosition;
        const URLCtor = URL;
        const SetCtor = Set;
        const MapCtor = Map;
        const setHas = Set.prototype.has;
        const setAdd = Set.prototype.add;
        const strIndexOf = String.prototype.indexOf;
        const strSlice = String.prototype.slice;
        const mapHas = Map.prototype.has;
        const mapGet = Map.prototype.get;
        const mapSet = Map.prototype.set;
        const arrayFrom = Array.from;
        const MO = MutationObserver;
        const moObserve = MutationObserver.prototype.observe;
        const moTakeRecords = MutationObserver.prototype.takeRecords;
        const addEv = EventTarget.prototype.addEventListener;
        const navObj = typeof navigation !== 'undefined' && navigation ? navigation : null;
        const encoder = typeof TextEncoder === 'function' ? new TextEncoder() : null;
        const encode = encoder ? TextEncoder.prototype.encode : null;

        const seen = new SetCtor();
        const observedShadowRoots = new SetCtor();
        let seenBytes = 0;
        let failed = false;
        let overflowed = false;

        const utf8Len = (s) => {
            if (encoder && encode) {
                return encode.call(encoder, s).length;
            }
            return s.length * 3;
        };

        const stripFragment = (u) => {
            if (!u) return '';
            const hash = strIndexOf.call(u, '#');
            return hash >= 0 ? strSlice.call(u, 0, hash) : u;
        };

        const isHttpUrl = (u) => {
            if (!u) return false;
            try {
                const parsed = new URLCtor(u);
                return parsed.protocol === 'http:' || parsed.protocol === 'https:';
            } catch (_) {
                return false;
            }
        };

        const getDocUrl = () => (docUrlGet ? docUrlGet.call(document) : document.URL);
        let lastDocUrl = getDocUrl();
        const getBase = () => (baseUriGet ? baseUriGet.call(document) : document.baseURI);
        const isElem = (n) => !!n && (nodeTypeGet ? nodeTypeGet.call(n) : n.nodeType) === 1;
        const isHtmlElem = (n) => isElem(n) && (nsUriGet ? nsUriGet.call(n) : n.namespaceURI) === HTML_NS;
        const localOf = (n) => toLower.call(localNameGet ? localNameGet.call(n) : n.localName);
        const isHtmlLink = (n) => isHtmlElem(n) && localOf(n) === 'link';
        const isHtmlBase = (n) => isHtmlElem(n) && localOf(n) === 'base';
        const obsOpts = {
            childList: true,
            subtree: true,
            attributes: true,
            attributeFilter: ['rel', 'href', 'target'],
            attributeOldValue: true,
        };
        const findLiveWinningBase = () => {
            const bases = qsa.call(document, 'base[href]');
            for (let i = 0; i < bases.length; i++) {
                if (isHtmlBase(bases[i])) return bases[i];
            }
            return null;
        };
        let lastKnownBase = getBase();
        let lastWinningBase = findLiveWinningBase();

        const hasIconToken = (rel) => {
            if (!rel) return false;
            const parts = split.call(toLower.call(rel), /\s+/);
            for (let i = 0; i < parts.length; i++) {
                if (parts[i] === 'icon') return true;
            }
            return false;
        };

        const recordHref = (raw, base) => {
            if (failed || !raw) return;
            const trimmed = trim.call(raw);
            if (!trimmed) return;
            let parsed;
            try {
                parsed = new URLCtor(trimmed, base);
            } catch (_) {
                return;
            }
            if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return;
            const resolved = parsed.href;
            if (setHas.call(seen, resolved)) return;
            const bytes = utf8Len(resolved);
            if (seen.size >= MAX_URLS || seenBytes + bytes > MAX_BYTES) {
                overflowed = true;
                failed = true;
                return;
            }
            setAdd.call(seen, resolved);
            seenBytes += bytes;
        };

        const collectElements = (node, linksOut, basesOut) => {
            if (!isElem(node)) return;
            if (isHtmlLink(node)) linksOut.push(node);
            else if (isHtmlBase(node)) basesOut.push(node);
            const subLinks = elQsa.call(node, 'link');
            for (let i = 0; i < subLinks.length; i++) {
                if (isHtmlLink(subLinks[i])) linksOut.push(subLinks[i]);
            }
            const subBases = elQsa.call(node, 'base');
            for (let i = 0; i < subBases.length; i++) {
                if (isHtmlBase(subBases[i])) basesOut.push(subBases[i]);
            }
        };

        let observer = null;
        // Discovers and observes any open ShadowRoots reachable from `root`. Returns true if any
        // newly-discovered (previously unobserved) open ShadowRoot currently contains an HTML
        // `<base>` element (which may have recomputed `document.baseURI` unobserved during the
        // current batch).
        const observeOpenShadowRoots = (root) => {
            if (!shadowRootGet || !srQsa) return false;
            let sawUnobservedShadowBase = false;
            const queue = [root];
            let visited = 0;
            while (queue.length > 0 && visited < 4096) {
                const container = queue.pop();
                let elems;
                if (container === document) {
                    elems = qsa.call(document, '*');
                } else {
                    elems = srQsa.call(container, '*');
                }
                for (let i = 0; i < elems.length && visited < 4096; i++) {
                    visited += 1;
                    const sr = shadowRootGet.call(elems[i]);
                    if (!sr) continue;
                    if (!setHas.call(observedShadowRoots, sr)) {
                        setAdd.call(observedShadowRoots, sr);
                        if (observer) {
                            moObserve.call(observer, sr, obsOpts);
                        }
                        const srBases = srQsa.call(sr, 'base');
                        for (let j = 0; j < srBases.length; j++) {
                            if (isHtmlBase(srBases[j])) {
                                sawUnobservedShadowBase = true;
                                break;
                            }
                        }
                    }
                    queue.push(sr);
                }
            }
            return sawUnobservedShadowBase;
        };

        const scan = () => {
            if (failed) return;
            try {
                observeOpenShadowRoots(document);
                const base = getBase();
                const links = qsa.call(document, 'link[rel~="icon" i]');
                for (let i = 0; i < links.length && !failed; i++) {
                    const el = links[i];
                    if (!isHtmlLink(el)) continue;
                    if (!hasIconToken(getAttr.call(el, 'rel'))) continue;
                    recordHref(getAttr.call(el, 'href'), base);
                }
                lastDocUrl = getDocUrl();
                lastKnownBase = base;
                lastWinningBase = findLiveWinningBase();
            } catch (_) {
                failed = true;
            }
        };

        const processRecords = (records, forcedDocUrl) => {
            if (failed || !records || records.length === 0) return;
            try {
                const sawUnobservedShadowBase = observeOpenShadowRoots(document);
                const hasForcedDocUrl =
                    typeof forcedDocUrl === 'string' && forcedDocUrl.length > 0;
                const docUrl = hasForcedDocUrl ? forcedDocUrl : getDocUrl();
                const prevDocUrl = lastDocUrl;
                const prevKnownBase = lastKnownBase;
                const prevWinningBase = lastWinningBase;
                const liveBase = getBase();
                const docUrlChanged =
                    !hasForcedDocUrl &&
                    isHttpUrl(prevDocUrl) &&
                    stripFragment(docUrl) !== stripFragment(prevDocUrl);
                const linkState = new MapCtor();
                const baseAttr = new MapCtor();
                const trackedLinks = new SetCtor();
                const trackedBases = new SetCtor();
                // Virtual parent map for exact reverse-playback of DOM tree connectivity.
                // Lazily seeded from live `node.parentNode` (which never mutates during the
                // callback) and updated as each `childList` record is undone in reverse order.
                // This accurately handles transient observer records on detached subtrees as
                // well as descendants removed from newly-inserted clones before delivery.
                const parentOf = new MapCtor();

                const ensureLink = (el) => {
                    setAdd.call(trackedLinks, el);
                    if (!mapHas.call(linkState, el)) {
                        mapSet.call(linkState, el, {
                            rel: getAttr.call(el, 'rel'),
                            href: getAttr.call(el, 'href'),
                        });
                    }
                    return mapGet.call(linkState, el);
                };

                const ensureBase = (el) => {
                    setAdd.call(trackedBases, el);
                    if (!mapHas.call(baseAttr, el)) {
                        mapSet.call(baseAttr, el, getAttr.call(el, 'href'));
                    }
                };

                const getParentIn = (pMap, n) => {
                    if (!mapHas.call(pMap, n)) {
                        mapSet.call(
                            pMap,
                            n,
                            parentNodeGet ? parentNodeGet.call(n) : n.parentNode
                        );
                    }
                    return mapGet.call(pMap, n);
                };

                // Light-DOM connectivity (strictly in `document`, never crossing a ShadowRoot):
                // used for winning `<base href>` selection and document `<link rel~="icon">`.
                const isInDocIn = (pMap, n) => {
                    let cur = n;
                    let steps = 0;
                    while (cur) {
                        if (cur === document) return true;
                        if (++steps > 4096) {
                            failed = true;
                            return false;
                        }
                        cur = getParentIn(pMap, cur);
                    }
                    return false;
                };

                // Full connected-tree connectivity (crossing open ShadowRoot hosts): used for
                // Chromium's `Document::ProcessBaseElement()` trigger detection, since inserting
                // an HTML `<base>` into a connected shadow root recomputes the document's frozen
                // base URL.
                const isConnectedIn = (pMap, n) => {
                    let cur = n;
                    let steps = 0;
                    while (cur) {
                        if (cur === document) return true;
                        if (++steps > 4096) {
                            failed = true;
                            return false;
                        }
                        const parent = getParentIn(pMap, cur);
                        if (parent) {
                            cur = parent;
                        } else if (
                            srHostGet &&
                            (nodeTypeGet ? nodeTypeGet.call(cur) : cur.nodeType) === 11
                        ) {
                            cur = srHostGet.call(cur);
                        } else {
                            return false;
                        }
                    }
                    return false;
                };

                const getParent = (n) => getParentIn(parentOf, n);
                const isInDoc = (n) => isInDocIn(parentOf, n);

                // Seed live end-of-batch HTML `<link>` and `<base>` elements.
                const liveLinks = qsa.call(document, 'link');
                for (let i = 0; i < liveLinks.length; i++) {
                    if (isHtmlLink(liveLinks[i])) ensureLink(liveLinks[i]);
                }
                const liveBases = qsa.call(document, 'base');
                for (let i = 0; i < liveBases.length; i++) {
                    if (isHtmlBase(liveBases[i])) ensureBase(liveBases[i]);
                }

                // Pass 1 over records: collect every HTML `<link>` and `<base>` touched in this
                // batch (including detached/transient targets and removed subtrees) and seed attrs.
                for (let r = 0; r < records.length; r++) {
                    const rec = records[r];
                    if (rec.type === 'childList') {
                        const tmpLinks = [];
                        const tmpBases = [];
                        for (let i = 0; i < rec.addedNodes.length; i++) {
                            collectElements(rec.addedNodes[i], tmpLinks, tmpBases);
                        }
                        for (let i = 0; i < rec.removedNodes.length; i++) {
                            collectElements(rec.removedNodes[i], tmpLinks, tmpBases);
                        }
                        for (let i = 0; i < tmpLinks.length; i++) ensureLink(tmpLinks[i]);
                        for (let i = 0; i < tmpBases.length; i++) ensureBase(tmpBases[i]);
                    } else if (rec.type === 'attributes') {
                        if (isHtmlLink(rec.target)) ensureLink(rec.target);
                        else if (isHtmlBase(rec.target)) ensureBase(rec.target);
                    }
                }

                // Pass 2 (dry-run connectivity replay): find the earliest record index where any
                // *connected* HTML `<base>` (including inside an observed connected ShadowRoot)
                // had an insertion, removal, `href`, or `target` change, triggering Chromium's
                // `Document::ProcessBaseElement()`. Mutations on detached subtrees or non-HTML
                // (e.g. SVG) `<base>` elements are ignored.
                let firstConnectedBaseRecomputeIdx = records.length;
                let anyConnectedBaseMovedInBatch = false;
                if (trackedBases.size > 0) {
                    const dryParentOf = new MapCtor();
                    const baseList = arrayFrom(trackedBases);
                    for (let r = records.length - 1; r >= 0 && !failed; r--) {
                        const rec = records[r];
                        if (rec.type === 'attributes') {
                            if (
                                isHtmlBase(rec.target) &&
                                (rec.attributeName === 'href' || rec.attributeName === 'target') &&
                                isConnectedIn(dryParentOf, rec.target)
                            ) {
                                firstConnectedBaseRecomputeIdx = r;
                            }
                        } else if (rec.type === 'childList') {
                            const beforeConn = [];
                            const beforeLight = [];
                            for (let i = 0; i < baseList.length; i++) {
                                beforeConn.push(isConnectedIn(dryParentOf, baseList[i]));
                                beforeLight.push(isInDocIn(dryParentOf, baseList[i]));
                            }
                            for (let i = 0; i < rec.addedNodes.length; i++) {
                                const n = rec.addedNodes[i];
                                if (getParentIn(dryParentOf, n) === rec.target) {
                                    mapSet.call(dryParentOf, n, null);
                                }
                            }
                            for (let i = 0; i < rec.removedNodes.length; i++) {
                                mapSet.call(dryParentOf, rec.removedNodes[i], rec.target);
                            }
                            for (let i = 0; i < baseList.length; i++) {
                                const afterConn = isConnectedIn(dryParentOf, baseList[i]);
                                const afterLight = isInDocIn(dryParentOf, baseList[i]);
                                if (beforeConn[i] !== afterConn) {
                                    firstConnectedBaseRecomputeIdx = r;
                                }
                                if (beforeLight[i] !== afterLight) {
                                    anyConnectedBaseMovedInBatch = true;
                                }
                            }
                        }
                    }
                }

                const unobservedShadowBaseRecompute =
                    sawUnobservedShadowBase ||
                    (firstConnectedBaseRecomputeIdx === records.length &&
                        liveBase !== prevKnownBase);

                const resolveActiveBases = (isHistoricalStep, stepIdx) => {
                    const withHref = [];
                    trackedBases.forEach((b) => {
                        if (failed) return;
                        if (!isInDoc(b)) return;
                        const h = mapGet.call(baseAttr, b);
                        if (h !== null && h !== undefined) {
                            withHref.push(b);
                        }
                    });
                    if (failed) return [];
                    if (withHref.length === 0) {
                        return docUrlChanged ? [docUrl, prevDocUrl] : [docUrl];
                    }
                    let winner = withHref[0];
                    if (withHref.length > 1) {
                        if (isHistoricalStep && anyConnectedBaseMovedInBatch) {
                            // Historical tree order among multiple light-DOM `<base>` elements
                            // when any connected light-DOM `<base>` was added, removed, or
                            // reordered in this batch cannot be reconstructed; fail closed.
                            failed = true;
                            return [];
                        }
                        for (let i = 0; i < withHref.length; i++) {
                            const conn = isConnGet ? isConnGet.call(withHref[i]) : withHref[i].isConnected;
                            if (!conn) {
                                failed = true;
                                return [];
                            }
                        }
                        for (let i = 1; i < withHref.length; i++) {
                            const pos = cmpPos.call(winner, withHref[i]);
                            if ((pos & 2) !== 0) {
                                winner = withHref[i];
                            }
                        }
                    }
                    if (!isHistoricalStep && !hasForcedDocUrl) {
                        // Exact live end-of-batch state: preserve Chromium's frozen `document.baseURI`
                        // verbatim instead of re-resolving relative `<base href>` against `docUrl`.
                        return [liveBase];
                    }
                    if (stepIdx <= firstConnectedBaseRecomputeIdx && winner === prevWinningBase) {
                        // No observed connected `<base>` mutation happened yet in this batch.
                        // If an unobserved shadow-root `<base>` recomputed `document.baseURI`
                        // during this batch (including mixed batches with a later `base.target`
                        // change or inside a `navigate` listener), include both the recomputed
                        // base and `prevKnownBase` so historical icons never fail open.
                        if (unobservedShadowBaseRecompute) {
                            const outBases = [prevKnownBase];
                            const rawH = mapGet.call(baseAttr, winner);
                            if (rawH !== null && rawH !== undefined) {
                                try {
                                    const recomp = new URLCtor(trim.call(rawH), docUrl).href;
                                    if (recomp !== prevKnownBase) outBases.push(recomp);
                                } catch (_) {}
                            }
                            if (
                                !hasForcedDocUrl &&
                                liveBase !== prevKnownBase &&
                                outBases.indexOf(liveBase) < 0
                            ) {
                                outBases.push(liveBase);
                            }
                            return outBases;
                        }
                        return [prevKnownBase];
                    }
                    const raw = mapGet.call(baseAttr, winner);
                    if (raw === null || raw === undefined) {
                        return docUrlChanged ? [docUrl, prevDocUrl] : [docUrl];
                    }
                    const bases = [];
                    const trimmed = trim.call(raw);
                    try {
                        bases.push(new URLCtor(trimmed, docUrl).href);
                    } catch (_) {
                        bases.push(docUrl);
                    }
                    if (docUrlChanged) {
                        try {
                            const alt = new URLCtor(trimmed, prevDocUrl).href;
                            if (alt !== bases[0]) bases.push(alt);
                        } catch (_) {
                            if (prevDocUrl !== bases[0]) bases.push(prevDocUrl);
                        }
                    }
                    return bases;
                };

                const recordLinkWithBases = (el, bases) => {
                    const st = mapGet.call(linkState, el);
                    if (!st || !hasIconToken(st.rel)) return;
                    for (let i = 0; i < bases.length && !failed; i++) {
                        recordHref(st.href, bases[i]);
                    }
                };

                const recordActiveLinks = (isHistoricalStep, stepIdx) => {
                    if (failed) return;
                    const activeIconLinks = [];
                    trackedLinks.forEach((el) => {
                        if (failed) return;
                        const st = mapGet.call(linkState, el);
                        if (st && hasIconToken(st.rel) && isInDoc(el)) {
                            activeIconLinks.push(el);
                        }
                    });
                    if (failed || activeIconLinks.length === 0) return;
                    const bases = resolveActiveBases(isHistoricalStep, stepIdx);
                    if (failed) return;
                    for (let i = 0; i < activeIconLinks.length && !failed; i++) {
                        recordLinkWithBases(activeIconLinks[i], bases);
                    }
                };

                // Record the live end-of-batch state.
                recordActiveLinks(false, records.length);

                // Walk records in reverse to reconstruct exact pre-record DOM connectivity and
                // attribute states at every step.
                for (let r = records.length - 1; r >= 0 && !failed; r--) {
                    const rec = records[r];
                    if (rec.type === 'attributes') {
                        if (isHtmlLink(rec.target)) {
                            const st = ensureLink(rec.target);
                            if (rec.attributeName === 'rel') st.rel = rec.oldValue;
                            else if (rec.attributeName === 'href') st.href = rec.oldValue;
                            if (hasIconToken(st.rel) && isInDoc(rec.target)) {
                                const bases = resolveActiveBases(true, r);
                                if (!failed) recordLinkWithBases(rec.target, bases);
                            }
                        } else if (
                            isHtmlBase(rec.target) &&
                            (rec.attributeName === 'href' || rec.attributeName === 'target')
                        ) {
                            if (rec.attributeName === 'href') {
                                mapSet.call(baseAttr, rec.target, rec.oldValue);
                            }
                            if (isInDoc(rec.target)) {
                                recordActiveLinks(true, r);
                            }
                        }
                    } else if (rec.type === 'childList') {
                        for (let i = 0; i < rec.addedNodes.length; i++) {
                            const n = rec.addedNodes[i];
                            if (getParent(n) === rec.target) {
                                mapSet.call(parentOf, n, null);
                            }
                        }
                        for (let i = 0; i < rec.removedNodes.length; i++) {
                            mapSet.call(parentOf, rec.removedNodes[i], rec.target);
                        }
                        if (
                            (rec.removedNodes.length > 0 ||
                                anyConnectedBaseMovedInBatch ||
                                r === firstConnectedBaseRecomputeIdx) &&
                            isConnectedIn(parentOf, rec.target)
                        ) {
                            recordActiveLinks(true, r);
                        }
                    }
                }
                if (!hasForcedDocUrl) {
                    lastDocUrl = docUrl;
                    lastKnownBase = liveBase;
                    lastWinningBase = findLiveWinningBase();
                }
            } catch (_) {
                failed = true;
            }
        };

        observer = new MO(processRecords);

        const flushPending = () => {
            if (failed) return;
            try {
                const taken = moTakeRecords.call(observer);
                if (taken.length > 0) processRecords(taken);
            } catch (_) {
                failed = true;
            }
        };

        const flushAndScan = () => {
            flushPending();
            scan();
        };

        const flushCurrentEntryChange = () => {
            if (failed) return;
            try {
                // Any pending mutations between our `navigate` capture listener and our
                // `currententrychange` capture listener happened inside page `navigate`
                // listeners — strictly BEFORE `document.URL` changed — so resolve them
                // exclusively against `lastDocUrl`, then `scan()` advances to the new URL.
                const taken = moTakeRecords.call(observer);
                if (taken.length > 0) processRecords(taken, lastDocUrl);
                scan();
            } catch (_) {
                failed = true;
            }
        };

        moObserve.call(observer, document, obsOpts);
        addEv.call(document, 'DOMContentLoaded', flushAndScan, true);
        addEv.call(window, 'load', flushAndScan, true);
        addEv.call(window, 'popstate', flushAndScan, true);
        if (navObj) {
            // `window.navigation` fires `navigate` synchronously BEFORE `history.replaceState`
            // / `pushState` updates `document.URL`, and `currententrychange` synchronously right
            // AFTER. Flushing pending DOM records on `navigate` preserves exact pre-navigation
            // URL resolution even across multiple same-turn history changes, while
            // `flushCurrentEntryChange` resolves `navigate`-listener mutations against the old
            // URL and advances `lastDocUrl` before any subsequent mutations.
            addEv.call(navObj, 'navigate', flushPending, true);
            addEv.call(navObj, 'currententrychange', flushCurrentEntryChange, true);
        }
        scan();

        globalThis.__tammaReadDeclaredIcons = () => {
            flushAndScan();
            if (failed) {
                return { ok: false, overflowed, urls: [] };
            }
            return { ok: true, urls: arrayFrom(seen) };
        };
    } catch (_) {
        globalThis.__tammaReadDeclaredIcons = () => ({ ok: false, urls: [] });
    }
})();"#;

/// JavaScript expression evaluated in [`DECLARED_ICONS_WORLD_NAME`] to read the accumulated
/// declared `<link rel~="icon">` URLs from [`DECLARED_ICONS_OBSERVER_JS`]. Fails closed
/// (`ok: false`) if the pre-document observer is missing or encountered an error.
pub const DECLARED_ICONS_READ_JS: &str = r#"(() => {
    if (typeof globalThis.__tammaReadDeclaredIcons === 'function') {
        return globalThis.__tammaReadDeclaredIcons();
    }
    return { ok: false, missing_observer: true, urls: [] };
})()"#;

/// One accessibility node from a page snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DomNode {
    pub node_id: String,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub input_type: Option<String>,
    pub autocomplete: Option<String>,
    pub field_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConsoleEntry {
    pub level: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// True ONLY when `url` targets the exact lowercase root `/favicon.ico` path (case-sensitive!)
/// with NO query string and NO fragment — matching the browser's own automatic icon probe
/// (never app fetches such as `/favicon.ico?app=1` or `/FAVICON.ICO`).
pub fn is_auto_favicon_ico_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.contains('?') || trimmed.contains('#') {
        return false;
    }
    let path = match trimmed.find("://") {
        Some(i) => {
            let scheme = &trimmed[..i];
            if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
                return false;
            }
            let after_scheme = &trimmed[i + 3..];
            match after_scheme.find('/') {
                Some(slash) => &after_scheme[slash..],
                None => "",
            }
        }
        None => trimmed,
    };
    path == "/favicon.ico"
}

fn trim_token_punctuation(token: &str) -> &str {
    token.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\''
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | '`'
                | ','
                | '.'
                | ';'
                | ':'
        )
    })
}

/// Extracts all standalone HTTP 4xx/5xx status codes from a console message,
/// ignoring digits embedded inside URLs or path tokens (e.g. `/favicon.ico?v=4041`
/// or `http://localhost/favicon.ico?v=404`).
pub fn extract_http_error_statuses(text: &str) -> Vec<u16> {
    let mut codes = Vec::new();
    for token in text.split_whitespace() {
        let stripped = trim_token_punctuation(token);
        if stripped.contains("://") || stripped.starts_with('/') {
            continue;
        }
        let bytes = stripped.as_bytes();
        let mut i = 0;
        while i + 3 <= bytes.len() {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let next_ok = i + 3 == bytes.len() || !bytes[i + 3].is_ascii_alphanumeric();
            if prev_ok
                && next_ok
                && bytes[i].is_ascii_digit()
                && bytes[i + 1].is_ascii_digit()
                && bytes[i + 2].is_ascii_digit()
            {
                if let Ok(code) = stripped[i..i + 3].parse::<u16>() {
                    if (400..=599).contains(&code) {
                        codes.push(code);
                    }
                }
            }
            i += 1;
        }
    }
    codes
}

/// Extracts the first standalone HTTP 4xx/5xx status code from a console message,
/// ignoring digits embedded inside URLs or path tokens.
pub fn extract_http_error_status(text: &str) -> Option<u16> {
    extract_http_error_statuses(text).into_iter().next()
}

/// True ONLY when a network response is positively identified as the browser's own automatic
/// `/favicon.ico` 404 probe: exact `/favicon.ico` (no query or fragment), `GET`, HTTP 404,
/// `resource_type == "other"`, and browser-initiated (`initiator_type == Some("other")`),
/// never a page script, `fetch`, `xhr`, or `POST`.
pub fn is_browser_favicon_probe_network(
    method: &str,
    url: &str,
    status: u16,
    resource_type: &str,
    initiator_type: Option<&str>,
) -> bool {
    method.eq_ignore_ascii_case("GET")
        && status == 404
        && is_auto_favicon_ico_url(url)
        && resource_type.eq_ignore_ascii_case("other")
        && initiator_type.is_some_and(|t| t.eq_ignore_ascii_case("other"))
}

/// Network metadata for a candidate automatic browser `/favicon.ico` 404 probe.
#[derive(Debug, Clone, Copy)]
pub struct FaviconProbeMeta<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub status: u16,
    pub status_text: Option<&'a str>,
    pub resource_type: &'a str,
    pub initiator_type: Option<&'a str>,
}

/// True ONLY when the whole console error message matches Chromium's single network-load 404
/// message structure for the recorded HTTP `status_text` (allowing any valid reason phrase such
/// as `Not Found (ENOENT)`, `Missing; no icon`, or phrases over 128 characters, while rejecting
/// mixed/compound messages or mismatched reason text).
pub fn is_exact_browser_favicon_404_message(text: &str, status_text: Option<&str>) -> bool {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("failed to load resource: 404") {
        return true;
    }
    if trimmed
        .eq_ignore_ascii_case("failed to load resource: the server responded with a status of 404")
    {
        return status_text.is_none_or(|s| s.trim().is_empty());
    }
    const PREFIX: &str = "failed to load resource: the server responded with a status of 404 (";
    if trimmed.len() > PREFIX.len()
        && trimmed.as_bytes()[..PREFIX.len()].eq_ignore_ascii_case(PREFIX.as_bytes())
        && trimmed.ends_with(')')
    {
        let reason = &trimmed[PREFIX.len()..trimmed.len() - 1];
        return match status_text {
            Some(recorded) => reason == recorded || reason == recorded.trim(),
            None => reason.is_empty() || reason.eq_ignore_ascii_case("not found"),
        };
    }
    false
}

/// True when `text` has Chromium's network-load 404 message prefix (before `status_text` is
/// known from the matching `Network.responseReceived` event, used only to hold an explicit
/// `/favicon.ico` 404 pending until its response metadata arrives for exact verification).
pub fn is_potential_browser_favicon_404_message(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("failed to load resource: 404")
        || trimmed.eq_ignore_ascii_case(
            "failed to load resource: the server responded with a status of 404",
        )
    {
        return true;
    }
    const PREFIX: &str = "failed to load resource: the server responded with a status of 404 (";
    trimmed.len() > PREFIX.len()
        && trimmed.as_bytes()[..PREFIX.len()].eq_ignore_ascii_case(PREFIX.as_bytes())
        && trimmed.ends_with(')')
}

/// Returns `true` ONLY when BOTH the network metadata positively identifies the browser's own
/// automatic `GET /favicon.ico` 404 icon probe AND the entire console message matches Chromium's
/// single network error format for that recorded response `status_text`.
pub fn is_sole_favicon_get_404_message(text: &str, probe: Option<FaviconProbeMeta<'_>>) -> bool {
    let Some(meta) = probe else {
        return false;
    };
    is_browser_favicon_probe_network(
        meta.method,
        meta.url,
        meta.status,
        meta.resource_type,
        meta.initiator_type,
    ) && is_exact_browser_favicon_404_message(text, meta.status_text)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NetworkEntry {
    pub method: String,
    pub url: String,
    pub status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_text: Option<String>,
    pub resource_type: String,
    pub request_headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loader_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    pub scale_factor: u32,
    pub mobile: bool,
}

impl Viewport {
    /// Named presets.
    pub fn preset(name: &str) -> Option<Viewport> {
        let v = |width, height, scale_factor, mobile| Viewport {
            width,
            height,
            scale_factor,
            mobile,
        };
        match name {
            "mobile" => Some(v(390, 844, 3, true)),
            "tablet" => Some(v(820, 1180, 2, true)),
            "laptop" => Some(v(1280, 800, 2, false)),
            "desktop" => Some(v(1440, 900, 1, false)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    Light,
    Dark,
    System,
}

/// Screenshot metadata; pixels go to the scoped media stream, not command IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScreenshotInfo {
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub digest: String,
}

/// Captured PNG screenshot bytes plus metadata (for local run artifacts outside the repo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenshotCapture {
    pub info: ScreenshotInfo,
    pub png_bytes: Vec<u8>,
}

/// What a new tab binds to.
#[derive(Debug, Clone, Copy)]
pub enum TabTarget<'a> {
    /// An in-app tab using a validated profile's data store.
    Profile(&'a ProfileHandle),
    /// An already open external tab the person granted.
    External { tab_id: &'a str },
}

fn unsupported<T>(backend: BackendKind, op: PreviewOp) -> Result<T> {
    Err(CuError::unsupported(format!(
        "{} does not support `{}`",
        backend.as_str(),
        op.as_str()
    )))
}

/// A browser backend. Optional operations default to an honest `UNSUPPORTED`.
/// A header only one origin's requests carry, added by the backend where the page can't read it:
/// the screen check's preview server and its per-session token.
#[derive(Clone, PartialEq, Eq)]
pub struct OriginSecret {
    /// `http://host:port`.
    pub origin: String,
    pub header: String,
    pub value: String,
}

impl Debug for OriginSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OriginSecret")
            .field("origin", &self.origin)
            .field("header", &self.header)
            .finish_non_exhaustive()
    }
}

pub trait BrowserBackend: Send + Sync + Debug {
    fn kind(&self) -> BackendKind;
    fn capabilities(&self) -> BackendCapabilities;
    fn open_tab(&self, target: TabTarget<'_>) -> Result<String>;
    fn close_tab(&self, tab: &str);
    fn document(&self, tab: &str) -> Result<DocumentInfo>;

    fn navigate(&self, _tab: &str, _url: &str) -> Result<DocumentInfo> {
        unsupported(self.kind(), PreviewOp::Navigate)
    }
    fn snapshot(&self, _tab: &str) -> Result<Vec<DomNode>> {
        unsupported(self.kind(), PreviewOp::Snapshot)
    }
    fn click(&self, _tab: &str, _node: &str) -> Result<()> {
        unsupported(self.kind(), PreviewOp::Click)
    }
    fn type_text(&self, _tab: &str, _node: &str, _text: &str) -> Result<()> {
        unsupported(self.kind(), PreviewOp::Type)
    }
    fn select(&self, _tab: &str, _node: &str, _value: &str) -> Result<()> {
        unsupported(self.kind(), PreviewOp::Select)
    }
    fn screenshot(&self, _tab: &str) -> Result<ScreenshotInfo> {
        unsupported(self.kind(), PreviewOp::Screenshot)
    }
    /// Captures a PNG screenshot with raw image bytes for artifact persistence.
    fn capture_screenshot_png(&self, _tab: &str) -> Result<ScreenshotCapture> {
        unsupported(self.kind(), PreviewOp::Screenshot)
    }
    /// From now on every request `tab` sends to `secret.origin` carries its header, out of the
    /// page's sight. Only the headless browser can.
    fn add_origin_header(&self, _tab: &str, _secret: &OriginSecret) -> Result<()> {
        Err(CuError::unsupported(format!(
            "{} can't add a header to one origin's requests",
            self.kind().as_str()
        )))
    }
    /// Evaluates a JavaScript expression in the page and returns its JSON value (headless audits).
    fn evaluate_json(&self, _tab: &str, _script: &str) -> Result<serde_json::Value> {
        unsupported(self.kind(), PreviewOp::Snapshot)
    }
    /// Reads `<link rel~="icon">` URLs declared in the current document along with the document's
    /// loader identity so visual verification can distinguish declared icons from the browser's
    /// automatic `/favicon.ico` probe.
    fn declared_icon_urls(&self, tab: &str) -> Result<DeclaredIconsSnapshot> {
        let loader_id = self.document(tab)?.loader_id;
        let val = self.evaluate_json(tab, DECLARED_ICONS_JS)?;
        let Some(arr) = val.as_array() else {
            return Err(CuError::internal(
                "declared icon inspection did not return a JSON array",
            ));
        };
        let urls = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim))
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        Ok(DeclaredIconsSnapshot { loader_id, urls })
    }
    fn console(&self, _tab: &str) -> Result<Vec<ConsoleEntry>> {
        unsupported(self.kind(), PreviewOp::Console)
    }
    fn network(&self, _tab: &str) -> Result<Vec<NetworkEntry>> {
        unsupported(self.kind(), PreviewOp::Network)
    }
    fn set_viewport(&self, _tab: &str, _v: &Viewport) -> Result<()> {
        unsupported(self.kind(), PreviewOp::Viewport)
    }
    fn set_appearance(&self, _tab: &str, _a: Appearance) -> Result<()> {
        unsupported(self.kind(), PreviewOp::Appearance)
    }
    fn set_recording(&self, _tab: &str, _on: bool) -> Result<()> {
        unsupported(self.kind(), PreviewOp::Recording)
    }
    /// Cookies visible to the tab's store (isolation evidence).
    fn cookie_count(&self, _tab: &str) -> Result<usize> {
        Err(CuError::unsupported("cookie inspection is not supported"))
    }
}

/// The production default until the Desktop broker attaches a real backend: every operation
/// reports why it is unavailable.
#[derive(Debug, Clone)]
pub struct UnattachedBackend {
    kind: BackendKind,
}

impl UnattachedBackend {
    pub fn new(kind: BackendKind) -> Self {
        UnattachedBackend { kind }
    }

    fn reason(&self) -> String {
        match self.kind {
            BackendKind::WryChild => {
                "the native child WebView is hosted by the Desktop shell, which is not attached"
                    .to_owned()
            }
            BackendKind::HeadlessChromium => {
                "no Chromium-based browser binary was found for headless execution".to_owned()
            }
            BackendKind::CdpChromium => {
                "no authorized local CDP endpoint is attached by the Desktop broker".to_owned()
            }
            BackendKind::ExtensionTab => {
                "the tab-scoped extension bridge is not enabled".to_owned()
            }
            BackendKind::SafariWebdriver => {
                "Safari WebDriver mode is not enabled on this host".to_owned()
            }
        }
    }
}

impl BrowserBackend for UnattachedBackend {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            backend: self.kind,
            available: false,
            headless: self.kind.is_headless(),
            reason: Some(self.reason()),
            supported: Vec::new(),
            persistent_profiles: false,
            passkeys: PasskeySupport::Unknown,
        }
    }

    fn open_tab(&self, _target: TabTarget<'_>) -> Result<String> {
        Err(CuError::unavailable(self.reason()))
    }

    fn close_tab(&self, _tab: &str) {}

    fn document(&self, _tab: &str) -> Result<DocumentInfo> {
        Err(CuError::unavailable(self.reason()))
    }
}

/// `scheme://host[:port]` of a URL, or `null` for opaque / unparsable URLs.
/// Strict origin of an http(s) URL, or `"null"`.
///
/// Anything a WHATWG parser could read differently from this function yields `"null"` (which
/// never matches a grant): backslashes, whitespace or control characters, userinfo, percent
/// encoding or non-ASCII in the host, empty or malformed hosts and invalid ports. Hosts are
/// lowercased and default ports dropped, matching WHATWG serialization.
pub fn origin_of(url: &str) -> String {
    const NULL: &str = "null";
    if url
        .chars()
        .any(|c| c == '\\' || c.is_whitespace() || c.is_control() || !c.is_ascii())
    {
        return NULL.to_owned();
    }
    let Some(i) = url.find("://") else {
        return NULL.to_owned();
    };
    let scheme = url[..i].to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => "80",
        "https" => "443",
        _ => return NULL.to_owned(),
    };
    let rest = &url[i + 3..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.contains('@') {
        return NULL.to_owned();
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let Some(close) = v6.find(']') else {
            return NULL.to_owned();
        };
        let (h, tail) = (&v6[..close], &v6[close + 1..]);
        if h.is_empty()
            || !h
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return NULL.to_owned();
        }
        let port = match tail.strip_prefix(':') {
            Some(p) => Some(p),
            None if tail.is_empty() => None,
            None => return NULL.to_owned(),
        };
        (format!("[{}]", h.to_ascii_lowercase()), port)
    } else {
        let (h, port) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        if h.is_empty()
            || h.starts_with('.')
            || h.contains("..")
            || !h
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return NULL.to_owned();
        }
        (h.to_ascii_lowercase(), port)
    };
    match port {
        None | Some("") => format!("{scheme}://{host}"),
        Some(p) => {
            if p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return NULL.to_owned();
            }
            match p.parse::<u16>() {
                Ok(n) if n.to_string() == default_port => format!("{scheme}://{host}"),
                Ok(n) => format!("{scheme}://{host}:{n}"),
                Err(_) => NULL.to_owned(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        assert_eq!(
            origin_of("https://App.test:8443/a?b"),
            "https://app.test:8443"
        );
        assert_eq!(
            origin_of("https://u:p@x.test/"),
            "null",
            "userinfo is refused"
        );
        for tricky in [
            "https://app.test\\@evil.test/",
            "https://evil.test%2f@app.test/",
            "https://app%2etest/",
            "https://app.test:99999/",
            "https:// app.test/",
            "https://аpp.test/",
            "https://[::1/",
        ] {
            assert_eq!(origin_of(tricky), "null", "{tricky}");
        }
        assert_eq!(origin_of("https://app.test:443/x"), "https://app.test");
        assert_eq!(origin_of("http://[::1]:9222/json"), "http://[::1]:9222");
        assert_eq!(origin_of("data:text/html,hi"), "null");
        assert_eq!(origin_of("file:///etc"), "null");
    }

    #[test]
    fn favicon_url_and_http_status_helpers_ignore_query_strings() {
        assert!(is_auto_favicon_ico_url("http://localhost:3000/favicon.ico"));
        assert!(is_auto_favicon_ico_url("https://example.org/favicon.ico"));
        assert!(is_auto_favicon_ico_url("/favicon.ico"));
        // Case-sensitive path matching: `/FAVICON.ICO` is NOT the browser's automatic probe.
        assert!(!is_auto_favicon_ico_url(
            "http://localhost:3000/FAVICON.ICO"
        ));
        assert!(!is_auto_favicon_ico_url("/FAVICON.ICO"));
        assert!(!is_auto_favicon_ico_url(
            "https://example.org/favicon.ico?v=1"
        ));
        assert!(!is_auto_favicon_ico_url(
            "http://localhost:3000/favicon.ico?app=1"
        ));
        assert!(!is_auto_favicon_ico_url("/favicon.ico#frag"));
        assert!(!is_auto_favicon_ico_url(
            "/api?next=https://example.org/favicon.ico"
        ));
        assert!(!is_auto_favicon_ico_url(
            "http://localhost/api?next=https://example.org/favicon.ico"
        ));
        assert!(!is_auto_favicon_ico_url("http://localhost/sub/favicon.ico"));
        assert!(!is_auto_favicon_ico_url("file:///favicon.ico"));

        assert_eq!(
            extract_http_error_status("GET http://localhost/favicon.ico?v=4041 returned HTTP 500"),
            Some(500)
        );
        assert_eq!(
            extract_http_error_status("GET http://localhost/favicon.ico?v=404 returned HTTP 500"),
            Some(500)
        );
        assert_eq!(
            extract_http_error_status("GET /favicon.ico?v=404 returned HTTP 502"),
            Some(502)
        );
        assert_eq!(
            extract_http_error_status(
                "Failed to load resource: the server responded with a status of 404 (Not Found)"
            ),
            Some(404)
        );
        assert_eq!(
            extract_http_error_status("Failed loading http://localhost/favicon.ico?v=404"),
            None
        );

        let probe_with_status = |status_text: Option<&'static str>| {
            Some(FaviconProbeMeta {
                method: "GET",
                url: "http://localhost:3000/favicon.ico",
                status: 404,
                status_text,
                resource_type: "other",
                initiator_type: Some("other"),
            })
        };
        let auto_probe = probe_with_status(Some("Not Found"));
        // Only exact known harmless browser 404 formats matching the recorded HTTP status text
        // with verified browser-initiated GET `/favicon.ico` metadata are suppressed.
        assert!(is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Not Found)",
            auto_probe,
        ));
        assert!(is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Missing)",
            probe_with_status(Some("Missing")),
        ));
        // Valid HTTP reason phrases with parens, semicolons, or >128 chars match recorded statusText.
        assert!(is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Not Found (ENOENT))",
            probe_with_status(Some("Not Found (ENOENT)")),
        ));
        assert!(is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Missing; no icon)",
            probe_with_status(Some("Missing; no icon")),
        ));
        let long_reason = "Resource not found on server ".repeat(8);
        assert!(long_reason.len() > 128);
        let long_msg = format!(
            "Failed to load resource: the server responded with a status of 404 ({long_reason})"
        );
        assert!(is_sole_favicon_get_404_message(
            &long_msg,
            Some(FaviconProbeMeta {
                method: "GET",
                url: "http://localhost:3000/favicon.ico",
                status: 404,
                status_text: Some(&long_reason),
                resource_type: "other",
                initiator_type: Some("other"),
            }),
        ));
        assert!(is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 ()",
            probe_with_status(Some("")),
        ));
        assert!(is_sole_favicon_get_404_message(
            "Failed to load resource: 404",
            auto_probe,
        ));
        // Mismatched reason phrase or trailing text/second error -> never dropped.
        assert!(!is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Missing)",
            auto_probe,
        ));
        assert!(!is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Missing) and TypeError: boom",
            probe_with_status(Some("Missing")),
        ));
        assert!(!is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Not Found); GET /app.js returned HTTP 404",
            auto_probe,
        ));
        // Uppercase `/FAVICON.ICO` -> never dropped.
        assert!(!is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Not Found)",
            Some(FaviconProbeMeta {
                method: "GET",
                url: "http://localhost:3000/FAVICON.ICO",
                status: 404,
                status_text: Some("Not Found"),
                resource_type: "other",
                initiator_type: Some("other"),
            }),
        ));
        // Missing metadata -> never dropped.
        assert!(!is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Not Found)",
            None,
        ));
        assert!(!is_sole_favicon_get_404_message(
            "GET /favicon.ico returned HTTP 404",
            None,
        ));
        // App fetch / script initiator / query string / POST / non-404 -> never dropped.
        assert!(!is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Not Found)",
            Some(FaviconProbeMeta {
                method: "GET",
                url: "http://localhost:3000/favicon.ico?app=1",
                status: 404,
                status_text: Some("Not Found"),
                resource_type: "fetch",
                initiator_type: Some("script"),
            }),
        ));
        assert!(!is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Not Found)",
            Some(FaviconProbeMeta {
                method: "GET",
                url: "http://localhost:3000/favicon.ico",
                status: 404,
                status_text: Some("Not Found"),
                resource_type: "fetch",
                initiator_type: Some("script"),
            }),
        ));
        assert!(!is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Not Found)",
            Some(FaviconProbeMeta {
                method: "POST",
                url: "http://localhost:3000/favicon.ico",
                status: 404,
                status_text: Some("Not Found"),
                resource_type: "other",
                initiator_type: Some("other"),
            }),
        ));
        assert!(!is_sole_favicon_get_404_message(
            "Failed to load resource: the server responded with a status of 404 (Not Found)",
            Some(FaviconProbeMeta {
                method: "GET",
                url: "http://localhost:3000/favicon.ico",
                status: 500,
                status_text: Some("Internal Server Error"),
                resource_type: "other",
                initiator_type: Some("other"),
            }),
        ));
        // Mixed messages -> never dropped even if probe metadata is present.
        assert!(!is_sole_favicon_get_404_message(
            "GET /favicon.ico returned HTTP 404 and TypeError: Cannot read properties of undefined",
            auto_probe,
        ));
        assert!(!is_sole_favicon_get_404_message(
            "GET /favicon.ico returned HTTP 404, app.js failed to load",
            auto_probe,
        ));
        assert!(!is_sole_favicon_get_404_message(
            "GET /favicon.ico returned HTTP 404; GET /app.js returned HTTP 404",
            auto_probe,
        ));
    }
}
