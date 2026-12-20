//! A deterministic in-memory browser backend for tests and demos. Cookies of profile-backed
//! tabs persist to `<profile_dir>/fake-cookies.json`, so profile separation and restart
//! continuity are observable without a real WebView. Clicking a node named `Sign in` sets a
//! `session` cookie for the current origin.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::backend::*;
use crate::audit::lock;
use crate::error::{CuError, Result};

/// Minimal valid 1x1 PNG used by `FakeBrowserBackend::capture_screenshot_png` for tests.
const FAKE_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

#[derive(Debug)]
struct Tab {
    url: String,
    document_seq: u64,
    store: Option<PathBuf>,
    external_cookies: BTreeMap<String, BTreeSet<String>>,
    viewport: Option<Viewport>,
    appearance: Appearance,
    recording: bool,
}

#[derive(Debug, Default)]
struct FakeState {
    next_tab: u64,
    tabs: HashMap<String, Tab>,
    /// Values typed per (tab, node) — test-only evidence; never exported as telemetry.
    typed: HashMap<(String, String), String>,
    selected: HashMap<(String, String), String>,
    clicks: u64,
    /// Optional scripted audit JSON returned by `evaluate_json` for visual-verify tests.
    visual_audit_json: Option<Value>,
    /// Optional scripted innerText returned by `evaluate_json` when checking `expect_text`.
    page_text: Option<String>,
    /// Scripted `link[rel~="icon"]` absolute URLs returned by `evaluate_json`.
    declared_icon_urls: Vec<String>,
    /// Optional scripted top-level document `loader_id` returned by `document()`.
    loader_id_override: Option<String>,
    /// Number of times declared icon inspection ran (used to verify clean collections skip it).
    declared_icon_evals: u64,
    /// When true, declared-icon inspection returns an error (simulates eval error / timeout).
    fail_declared_icons: bool,
    /// Optional custom console entries (replaces default fixture entries when set).
    console_override: Option<Vec<ConsoleEntry>>,
    /// Optional custom DOM snapshot nodes (replaces default `NODES` when set).
    snapshot_override: Option<Vec<DomNode>>,
    /// Optional custom network entries (replaces default fixture entries when set).
    network_override: Option<Vec<NetworkEntry>>,
    /// When true, `network` returns an error (for testing transient retrieval failure).
    fail_network: bool,
    /// When set, `navigate` fails with `Unavailable` whenever the URL contains this substring.
    fail_navigate_contains: Option<String>,
    /// When true, `capture_screenshot_png` fails to simulate screenshot write/capture errors.
    fail_screenshot: bool,
    /// When set, `open_tab` fails with this error (simulates Chrome failing to start).
    fail_open_tab: Option<CuError>,
    /// URLs passed to `navigate` (test evidence).
    navigated_urls: Vec<String>,
    /// Origins given a header (`add_origin_header`), with how many navigations came before.
    origin_secrets: Vec<(OriginSecret, usize)>,
    /// When set, `add_origin_header` fails with this error.
    fail_origin_header: Option<CuError>,
}

/// The fake backend; clones share state.
#[derive(Debug, Clone)]
pub struct FakeBrowserBackend {
    kind: BackendKind,
    supported: Vec<PreviewOp>,
    state: Arc<Mutex<FakeState>>,
}

impl FakeBrowserBackend {
    /// A backend of `kind` with that backend's realistic supported subset.
    pub fn new(kind: BackendKind) -> Self {
        let supported = match kind {
            BackendKind::WryChild | BackendKind::HeadlessChromium | BackendKind::CdpChromium => {
                PreviewOp::ALL.to_vec()
            }
            BackendKind::ExtensionTab => PreviewOp::ALL
                .into_iter()
                .filter(|op| !matches!(op, PreviewOp::Recording | PreviewOp::Viewport))
                .collect(),
            BackendKind::SafariWebdriver => vec![
                PreviewOp::Navigate,
                PreviewOp::Snapshot,
                PreviewOp::Click,
                PreviewOp::Type,
                PreviewOp::Select,
                PreviewOp::Screenshot,
                PreviewOp::Viewport,
            ],
        };
        FakeBrowserBackend {
            kind,
            supported,
            state: Arc::new(Mutex::new(FakeState::default())),
        }
    }

    /// Simulates an SPA replacing the document without changing the URL.
    pub fn replace_document(&self, tab: &str) {
        if let Some(t) = lock(&self.state).tabs.get_mut(tab) {
            t.document_seq += 1;
        }
    }

    /// Pre-creates an external tab the person already has open at `url`.
    pub fn open_tab_external_for_test(&self, tab: &str, url: &str) {
        lock(&self.state).tabs.insert(
            tab.to_owned(),
            Tab {
                url: url.to_owned(),
                document_seq: 1,
                store: None,
                external_cookies: BTreeMap::new(),
                viewport: None,
                appearance: Appearance::System,
                recording: false,
            },
        );
    }

    /// Simulates the person navigating an external tab themselves.
    pub fn external_navigate(&self, tab: &str, url: &str) {
        if let Some(t) = lock(&self.state).tabs.get_mut(tab) {
            t.url = url.to_owned();
            t.document_seq += 1;
        }
    }

    /// What was typed into `node` (test evidence only).
    pub fn typed_value(&self, tab: &str, node: &str) -> Option<String> {
        lock(&self.state)
            .typed
            .get(&(tab.to_owned(), node.to_owned()))
            .cloned()
    }

    pub fn clicks(&self) -> u64 {
        lock(&self.state).clicks
    }

    pub fn recording(&self, tab: &str) -> bool {
        lock(&self.state).tabs.get(tab).is_some_and(|t| t.recording)
    }

    /// Configures a deterministic [`super::visual_audit::PageVisualAudit`] JSON payload for
    /// headless visual-verify logic tests (without launching Chrome).
    pub fn set_visual_audit(&self, audit: Value) {
        lock(&self.state).visual_audit_json = Some(audit);
    }

    /// Configures page body text returned by `evaluate_json` for `expect_text` assertions.
    pub fn set_page_text(&self, text: impl Into<String>) {
        lock(&self.state).page_text = Some(text.into());
    }

    /// Configures declared `link[rel~="icon"]` URLs returned by `evaluate_json`.
    pub fn set_declared_icon_urls(&self, urls: Vec<String>) {
        lock(&self.state).declared_icon_urls = urls;
    }

    /// Configures the current document `loader_id` returned by `document()`.
    pub fn set_loader_id(&self, loader_id: Option<String>) {
        lock(&self.state).loader_id_override = loader_id;
    }

    /// Configures whether declared-icon inspection fails (simulating eval error / timeout).
    pub fn set_fail_declared_icons(&self, fail: bool) {
        lock(&self.state).fail_declared_icons = fail;
    }

    /// Number of times declared icon inspection was evaluated.
    pub fn declared_icon_eval_count(&self) -> u64 {
        lock(&self.state).declared_icon_evals
    }

    /// Replaces the default fake console entries (pass `vec![]` for a clean console).
    pub fn set_console(&self, entries: Vec<ConsoleEntry>) {
        lock(&self.state).console_override = Some(entries);
    }

    /// Replaces the default fake DOM snapshot nodes returned by `snapshot()`.
    pub fn set_snapshot(&self, nodes: Vec<DomNode>) {
        lock(&self.state).snapshot_override = Some(nodes);
    }

    /// Replaces the default fake network entries (pass `vec![]` for a clean network log).
    pub fn set_network(&self, entries: Vec<NetworkEntry>) {
        lock(&self.state).network_override = Some(entries);
    }

    /// Causes `network` to return an error when `fail` is true.
    pub fn set_fail_network(&self, fail: bool) {
        lock(&self.state).fail_network = fail;
    }

    /// Causes `navigate` to fail whenever the URL contains `needle`.
    pub fn fail_navigate_on(&self, needle: impl Into<String>) {
        lock(&self.state).fail_navigate_contains = Some(needle.into());
    }

    /// Causes `capture_screenshot_png` to return an error.
    pub fn set_fail_screenshot(&self, fail: bool) {
        lock(&self.state).fail_screenshot = fail;
    }

    /// Causes `open_tab` to return `err` (simulates a browser launch / sandbox failure).
    pub fn set_fail_open_tab(&self, err: Option<CuError>) {
        lock(&self.state).fail_open_tab = err;
    }

    /// Causes `add_origin_header` to return `err`.
    pub fn set_fail_origin_header(&self, err: Option<CuError>) {
        lock(&self.state).fail_origin_header = err;
    }

    /// The origin headers added, each with the number of navigations before it.
    pub fn origin_secrets(&self) -> Vec<(OriginSecret, usize)> {
        lock(&self.state).origin_secrets.clone()
    }

    /// Returns all URLs passed to `navigate` (in order).
    pub fn navigated_urls(&self) -> Vec<String> {
        lock(&self.state).navigated_urls.clone()
    }

    fn cookies_path(store: &std::path::Path) -> PathBuf {
        store.join("fake-cookies.json")
    }

    fn load(store: &std::path::Path) -> BTreeMap<String, BTreeSet<String>> {
        std::fs::read(Self::cookies_path(store))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn set_cookie(tab: &mut Tab, origin: &str, name: &str) -> Result<()> {
        match &tab.store {
            Some(store) => {
                let mut jar = Self::load(store);
                jar.entry(origin.to_owned())
                    .or_default()
                    .insert(name.to_owned());
                let bytes = serde_json::to_vec(&jar)
                    .expect("invariant: cookie jar JSON serialization is infallible");
                std::fs::write(Self::cookies_path(store), bytes)?;
            }
            None => {
                tab.external_cookies
                    .entry(origin.to_owned())
                    .or_default()
                    .insert(name.to_owned());
            }
        }
        Ok(())
    }

    fn with_tab<T>(&self, tab: &str, f: impl FnOnce(&mut Tab) -> Result<T>) -> Result<T> {
        let mut st = lock(&self.state);
        let t = st
            .tabs
            .get_mut(tab)
            .ok_or_else(|| CuError::not_found("tab is closed"))?;
        f(t)
    }

    fn doc(tab_id: &str, t: &Tab, loader_id: Option<String>) -> DocumentInfo {
        DocumentInfo {
            url: t.url.clone(),
            document_id: format!("{tab_id}#doc{}", t.document_seq),
            origin: origin_of(&t.url),
            loader_id,
        }
    }

    fn require(&self, op: PreviewOp) -> Result<()> {
        if self.supported.contains(&op) {
            Ok(())
        } else {
            Err(CuError::unsupported(format!(
                "{} does not support `{}`",
                self.kind.as_str(),
                op.as_str()
            )))
        }
    }
}

/// (node_id, role, name, input_type, autocomplete)
type NodeFixture = (
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
);

const NODES: &[NodeFixture] = &[
    // (node_id, role, name, input_type, autocomplete)
    ("n1", "button", "Sign in", None, None),
    ("n2", "textbox", "Email", Some("email"), Some("email")),
    (
        "n3",
        "textbox",
        "Password",
        Some("password"),
        Some("current-password"),
    ),
    ("n4", "combobox", "Plan", None, None),
];

impl BrowserBackend for FakeBrowserBackend {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            backend: self.kind,
            available: true,
            headless: self.kind.is_headless(),
            reason: None,
            supported: self.supported.clone(),
            persistent_profiles: matches!(self.kind, BackendKind::WryChild),
            passkeys: match self.kind {
                BackendKind::WryChild | BackendKind::SafariWebdriver => PasskeySupport::OsMediated,
                _ => PasskeySupport::Unknown,
            },
        }
    }

    fn open_tab(&self, target: TabTarget<'_>) -> Result<String> {
        let mut st = lock(&self.state);
        if let Some(err) = st.fail_open_tab.clone() {
            return Err(err);
        }
        st.next_tab += 1;
        let (id, store, url) = match target {
            TabTarget::Profile(p) => (
                format!("tab-{}", st.next_tab),
                Some(p.dir.clone()),
                "about:blank".to_owned(),
            ),
            TabTarget::External { tab_id } => (tab_id.to_owned(), None, "about:blank".to_owned()),
        };
        let existing_url = st.tabs.get(&id).map(|t| t.url.clone());
        st.tabs.insert(
            id.clone(),
            Tab {
                url: existing_url.unwrap_or(url),
                document_seq: 1,
                store,
                external_cookies: BTreeMap::new(),
                viewport: None,
                appearance: Appearance::System,
                recording: false,
            },
        );
        Ok(id)
    }

    fn close_tab(&self, tab: &str) {
        lock(&self.state).tabs.remove(tab);
    }

    fn document(&self, tab: &str) -> Result<DocumentInfo> {
        let st = lock(&self.state);
        let t = st
            .tabs
            .get(tab)
            .ok_or_else(|| CuError::not_found("tab is closed"))?;
        Ok(Self::doc(tab, t, st.loader_id_override.clone()))
    }

    fn add_origin_header(&self, _tab: &str, secret: &OriginSecret) -> Result<()> {
        let mut st = lock(&self.state);
        if let Some(err) = st.fail_origin_header.clone() {
            return Err(err);
        }
        let before = st.navigated_urls.len();
        st.origin_secrets.push((secret.clone(), before));
        Ok(())
    }

    fn navigate(&self, tab: &str, url: &str) -> Result<DocumentInfo> {
        self.require(PreviewOp::Navigate)?;
        let mut st = lock(&self.state);
        if let Some(needle) = st.fail_navigate_contains.as_deref() {
            if url.contains(needle) {
                return Err(CuError::unavailable(format!(
                    "navigation failed: net::ERR_CONNECTION_REFUSED ({url})"
                )));
            }
        }
        st.navigated_urls.push(url.to_owned());
        let loader_id = st.loader_id_override.clone();
        let t = st
            .tabs
            .get_mut(tab)
            .ok_or_else(|| CuError::not_found("tab is closed"))?;
        t.url = url.to_owned();
        t.document_seq += 1;
        Ok(Self::doc(tab, t, loader_id))
    }

    fn snapshot(&self, tab: &str) -> Result<Vec<DomNode>> {
        self.require(PreviewOp::Snapshot)?;
        let st = lock(&self.state);
        if !st.tabs.contains_key(tab) {
            return Err(CuError::not_found("tab is closed"));
        }
        if let Some(custom) = st.snapshot_override.as_ref() {
            return Ok(custom
                .iter()
                .map(|node| {
                    let mut n = node.clone();
                    if let Some(v) = st
                        .typed
                        .get(&(tab.to_owned(), n.node_id.clone()))
                        .or_else(|| st.selected.get(&(tab.to_owned(), n.node_id.clone())))
                    {
                        n.value = Some(v.clone());
                    }
                    n
                })
                .collect());
        }
        Ok(NODES
            .iter()
            .map(|(id, role, name, input_type, autocomplete)| DomNode {
                node_id: (*id).to_owned(),
                role: (*role).to_owned(),
                name: (*name).to_owned(),
                value: st
                    .typed
                    .get(&(tab.to_owned(), (*id).to_owned()))
                    .or_else(|| st.selected.get(&(tab.to_owned(), (*id).to_owned())))
                    .cloned(),
                input_type: input_type.map(str::to_owned),
                autocomplete: autocomplete.map(str::to_owned),
                field_name: name.to_ascii_lowercase(),
            })
            .collect())
    }

    fn click(&self, tab: &str, node: &str) -> Result<()> {
        self.require(PreviewOp::Click)?;
        let mut st = lock(&self.state);
        st.clicks += 1;
        let t = st
            .tabs
            .get_mut(tab)
            .ok_or_else(|| CuError::not_found("tab is closed"))?;
        if node == "n1" {
            let origin = origin_of(&t.url);
            Self::set_cookie(t, &origin, "session")?;
        }
        Ok(())
    }

    fn type_text(&self, tab: &str, node: &str, text: &str) -> Result<()> {
        self.require(PreviewOp::Type)?;
        lock(&self.state)
            .typed
            .insert((tab.to_owned(), node.to_owned()), text.to_owned());
        Ok(())
    }

    fn select(&self, tab: &str, node: &str, value: &str) -> Result<()> {
        self.require(PreviewOp::Select)?;
        lock(&self.state)
            .selected
            .insert((tab.to_owned(), node.to_owned()), value.to_owned());
        Ok(())
    }

    fn screenshot(&self, tab: &str) -> Result<ScreenshotInfo> {
        self.require(PreviewOp::Screenshot)?;
        self.with_tab(tab, |t| {
            let v = t.viewport.unwrap_or(Viewport {
                width: 1280,
                height: 800,
                scale_factor: 1,
                mobile: false,
            });
            let digest = hex::encode(Sha256::digest(
                format!("{}{}{:?}", t.url, t.document_seq, t.appearance).as_bytes(),
            ));
            Ok(ScreenshotInfo {
                width: v.width * v.scale_factor,
                height: v.height * v.scale_factor,
                bytes: (v.width * v.height) as usize / 8,
                digest,
            })
        })
    }

    fn capture_screenshot_png(&self, tab: &str) -> Result<ScreenshotCapture> {
        self.require(PreviewOp::Screenshot)?;
        if lock(&self.state).fail_screenshot {
            return Err(CuError::internal("simulated screenshot failure"));
        }
        let info = self.screenshot(tab)?;
        let bytes = FAKE_PNG.to_vec();
        Ok(ScreenshotCapture {
            info: ScreenshotInfo {
                width: info.width,
                height: info.height,
                bytes: bytes.len(),
                digest: hex::encode(Sha256::digest(&bytes)),
            },
            png_bytes: bytes,
        })
    }

    fn evaluate_json(&self, tab: &str, script: &str) -> Result<Value> {
        let mut st = lock(&self.state);
        if !st.tabs.contains_key(tab) {
            return Err(CuError::not_found("tab is closed"));
        }
        if script.contains("document.body.innerText") {
            return Ok(Value::String(st.page_text.clone().unwrap_or_default()));
        }
        if script.contains("link[rel~=\"icon\"") {
            st.declared_icon_evals += 1;
            if st.fail_declared_icons {
                return Err(CuError::unavailable("declared icon eval timed out"));
            }
            return Ok(json!(st.declared_icon_urls));
        }
        if let Some(audit) = &st.visual_audit_json {
            return Ok(audit.clone());
        }
        Ok(json!({
            "title": "Fake Page",
            "viewport_width": 1280.0,
            "viewport_height": 800.0,
            "scroll_width": 1280.0,
            "scroll_height": 800.0,
            "layout_issues": [],
            "broken_images": [],
            "broken_links": [],
            "contrast_issues": [],
            "contrast_measured_count": 3
        }))
    }

    fn console(&self, tab: &str) -> Result<Vec<ConsoleEntry>> {
        self.require(PreviewOp::Console)?;
        let st = lock(&self.state);
        let t = st
            .tabs
            .get(tab)
            .ok_or_else(|| CuError::not_found("tab is closed"))?;
        if let Some(entries) = &st.console_override {
            return Ok(entries.clone());
        }
        Ok(vec![
            ConsoleEntry {
                level: "info".into(),
                text: format!("loaded {}", t.url),
                url: None,
                request_id: None,
            },
            ConsoleEntry {
                level: "error".into(),
                text: "auth failed: Authorization: Bearer abc.def.ghi".into(),
                url: None,
                request_id: None,
            },
            ConsoleEntry {
                level: "warning".into(),
                text: "deprecated api".into(),
                url: None,
                request_id: None,
            },
        ])
    }

    fn network(&self, tab: &str) -> Result<Vec<NetworkEntry>> {
        self.require(PreviewOp::Network)?;
        let st = lock(&self.state);
        if st.fail_network {
            return Err(CuError::unavailable("fake network log unavailable"));
        }
        let t = st
            .tabs
            .get(tab)
            .ok_or_else(|| CuError::not_found("tab is closed"))?;
        if let Some(entries) = &st.network_override {
            return Ok(entries.clone());
        }
        let origin = origin_of(&t.url);
        Ok(vec![
            NetworkEntry {
                method: "GET".into(),
                url: format!("{origin}/api/me?access_token=abc123&view=full"),
                status: 200,
                status_text: Some("OK".into()),
                resource_type: "fetch".into(),
                request_headers: vec![
                    ("Authorization".into(), "Bearer abc123".into()),
                    ("Accept".into(), "application/json".into()),
                ],
                request_id: None,
                initiator_type: None,
                loader_id: None,
            },
            NetworkEntry {
                method: "GET".into(),
                url: format!("{origin}/static/app.js"),
                status: 200,
                status_text: Some("OK".into()),
                resource_type: "script".into(),
                request_headers: Vec::new(),
                request_id: None,
                initiator_type: None,
                loader_id: None,
            },
            NetworkEntry {
                method: "POST".into(),
                url: format!("{origin}/api/fail"),
                status: 500,
                status_text: Some("Internal Server Error".into()),
                resource_type: "fetch".into(),
                request_headers: vec![("Cookie".into(), "session=1".into())],
                request_id: None,
                initiator_type: None,
                loader_id: None,
            },
        ])
    }

    fn set_viewport(&self, tab: &str, v: &Viewport) -> Result<()> {
        self.require(PreviewOp::Viewport)?;
        self.with_tab(tab, |t| {
            t.viewport = Some(*v);
            Ok(())
        })
    }

    fn set_appearance(&self, tab: &str, a: Appearance) -> Result<()> {
        self.require(PreviewOp::Appearance)?;
        self.with_tab(tab, |t| {
            t.appearance = a;
            Ok(())
        })
    }

    fn set_recording(&self, tab: &str, on: bool) -> Result<()> {
        self.require(PreviewOp::Recording)?;
        self.with_tab(tab, |t| {
            t.recording = on;
            Ok(())
        })
    }

    fn cookie_count(&self, tab: &str) -> Result<usize> {
        self.with_tab(tab, |t| {
            let origin = origin_of(&t.url);
            let jar = match &t.store {
                Some(store) => Self::load(store),
                None => t.external_cookies.clone(),
            };
            Ok(jar.get(&origin).map_or(0, BTreeSet::len))
        })
    }
}
