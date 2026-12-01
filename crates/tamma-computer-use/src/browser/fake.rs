//! A deterministic in-memory browser backend for tests and demos. Cookies of profile-backed
//! tabs persist to `<profile_dir>/fake-cookies.json`, so profile separation and restart
//! continuity are observable without a real WebView. Clicking a node named `Sign in` sets a
//! `session` cookie for the current origin.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

use super::backend::*;
use crate::audit::lock;
use crate::error::{CuError, Result};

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
                    .map_err(|_| CuError::internal("cookie jar encode failed"))?;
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

    fn doc(tab_id: &str, t: &Tab) -> DocumentInfo {
        DocumentInfo {
            url: t.url.clone(),
            document_id: format!("{tab_id}#doc{}", t.document_seq),
            origin: origin_of(&t.url),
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
        self.with_tab(tab, |t| Ok(Self::doc(tab, t)))
    }

    fn navigate(&self, tab: &str, url: &str) -> Result<DocumentInfo> {
        self.require(PreviewOp::Navigate)?;
        self.with_tab(tab, |t| {
            t.url = url.to_owned();
            t.document_seq += 1;
            Ok(Self::doc(tab, t))
        })
    }

    fn snapshot(&self, tab: &str) -> Result<Vec<DomNode>> {
        self.require(PreviewOp::Snapshot)?;
        let st = lock(&self.state);
        if !st.tabs.contains_key(tab) {
            return Err(CuError::not_found("tab is closed"));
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

    fn console(&self, tab: &str) -> Result<Vec<ConsoleEntry>> {
        self.require(PreviewOp::Console)?;
        self.with_tab(tab, |t| {
            Ok(vec![
                ConsoleEntry {
                    level: "info".into(),
                    text: format!("loaded {}", t.url),
                },
                ConsoleEntry {
                    level: "error".into(),
                    text: "auth failed: Authorization: Bearer abc.def.ghi".into(),
                },
                ConsoleEntry {
                    level: "warning".into(),
                    text: "deprecated api".into(),
                },
            ])
        })
    }

    fn network(&self, tab: &str) -> Result<Vec<NetworkEntry>> {
        self.require(PreviewOp::Network)?;
        self.with_tab(tab, |t| {
            let origin = origin_of(&t.url);
            Ok(vec![
                NetworkEntry {
                    method: "GET".into(),
                    url: format!("{origin}/api/me?access_token=abc123&view=full"),
                    status: 200,
                    resource_type: "fetch".into(),
                    request_headers: vec![
                        ("Authorization".into(), "Bearer abc123".into()),
                        ("Accept".into(), "application/json".into()),
                    ],
                },
                NetworkEntry {
                    method: "GET".into(),
                    url: format!("{origin}/static/app.js"),
                    status: 200,
                    resource_type: "script".into(),
                    request_headers: Vec::new(),
                },
                NetworkEntry {
                    method: "POST".into(),
                    url: format!("{origin}/api/fail"),
                    status: 500,
                    resource_type: "fetch".into(),
                    request_headers: vec![("Cookie".into(), "session=1".into())],
                },
            ])
        })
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
