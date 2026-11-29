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
    /// An external Chromium debug profile over a local CDP endpoint.
    CdpChromium,
    /// A tab-scoped extension bridge in an existing browser profile.
    ExtensionTab,
    /// Safari through WebDriver mode.
    SafariWebdriver,
}

impl BackendKind {
    pub const ALL: [BackendKind; 4] = [
        BackendKind::WryChild,
        BackendKind::CdpChromium,
        BackendKind::ExtensionTab,
        BackendKind::SafariWebdriver,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            BackendKind::WryChild => "wry_child",
            BackendKind::CdpChromium => "cdp_chromium",
            BackendKind::ExtensionTab => "extension_tab",
            BackendKind::SafariWebdriver => "safari_webdriver",
        }
    }

    /// External backends attach to a tab the person already has open.
    pub fn is_external(self) -> bool {
        !matches!(self, BackendKind::WryChild)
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
}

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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NetworkEntry {
    pub method: String,
    pub url: String,
    pub status: u16,
    pub resource_type: String,
    pub request_headers: Vec<(String, String)>,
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
pub fn origin_of(url: &str) -> String {
    let Some(i) = url.find("://") else {
        return "null".to_owned();
    };
    let scheme = url[..i].to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return "null".to_owned();
    }
    let rest = &url[i + 3..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority.rsplit('@').next().unwrap_or(authority);
    if host.is_empty() {
        return "null".to_owned();
    }
    format!("{scheme}://{}", host.to_ascii_lowercase())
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
        assert_eq!(origin_of("https://u:p@x.test/"), "https://x.test");
        assert_eq!(origin_of("data:text/html,hi"), "null");
        assert_eq!(origin_of("file:///etc"), "null");
    }
}
