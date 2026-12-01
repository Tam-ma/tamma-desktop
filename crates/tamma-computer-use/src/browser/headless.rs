//! Dedicated headless Chromium / Chrome backend over local loopback CDP.
//!
//! Always launches with `--headless=new` and an ephemeral profile directory (never a visible
//! window, never a hidden visible browser tab, never the user's persistent profile). Child
//! browser processes are terminated on `close_tab` and on `Drop`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::backend::*;
use super::cdp::{CdpClient, CdpEvent};
use super::profile::ProfileKind;
use crate::audit::lock;
use crate::error::{CuError, Result};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(12);
const NAV_TIMEOUT: Duration = Duration::from_secs(15);

/// Environment variable to override the Chromium / Chrome binary path.
pub const HEADLESS_BROWSER_ENV: &str = "TAMMA_HEADLESS_BROWSER";

/// Default viewport for headless visual verification.
pub const DEFAULT_VIEWPORT: Viewport = Viewport {
    width: 1280,
    height: 800,
    scale_factor: 1,
    mobile: false,
};

/// Discovers an installed Chromium-based browser executable on this host.
pub fn find_chromium_binary() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(HEADLESS_BROWSER_ENV) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(target_os = "macos")]
    {
        for candidate in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    #[cfg(windows)]
    {
        let bases: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect();
        let rels = [
            "Google\\Chrome\\Application\\chrome.exe",
            "Chromium\\Application\\chrome.exe",
            "Microsoft\\Edge\\Application\\msedge.exe",
            "BraveSoftware\\Brave-Browser\\Application\\brave.exe",
        ];
        for base in &bases {
            for rel in &rels {
                let p = base.join(rel);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        let names: &[&str] = if cfg!(windows) {
            &["chrome.exe", "chromium.exe", "msedge.exe"]
        } else {
            &[
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
                "microsoft-edge",
            ]
        };
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Builds the strictly headless Chromium launch arguments.
///
/// Exposed for unit verification that `--headless=new`, loopback-only debugging and an isolated
/// ephemeral `--user-data-dir` are always present.
pub fn headless_launch_args(profile_dir: &Path, viewport: Viewport) -> Vec<String> {
    let mut args = vec![
        "--headless=new".to_owned(),
        "--disable-gpu".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-extensions".to_owned(),
        "--disable-background-networking".to_owned(),
        "--disable-component-update".to_owned(),
        "--disable-sync".to_owned(),
        "--metrics-recording-only".to_owned(),
        "--mute-audio".to_owned(),
        "--disable-dev-shm-usage".to_owned(),
        "--remote-debugging-port=0".to_owned(),
        "--remote-debugging-address=127.0.0.1".to_owned(),
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--window-size={},{}", viewport.width, viewport.height),
    ];
    #[cfg(target_os = "linux")]
    {
        if std::env::var("CI").is_ok() {
            args.push("--no-sandbox".to_owned());
        }
    }
    args.push("about:blank".to_owned());
    args
}

#[derive(Debug)]
struct HeadlessTab {
    child: Child,
    cdp: CdpClient,
    session_id: String,
    target_id: String,
    url: String,
    document_seq: u64,
    viewport: Viewport,
    console: Vec<ConsoleEntry>,
    network: Vec<NetworkEntry>,
}

impl HeadlessTab {
    fn ingest(&mut self, events: Vec<CdpEvent>) {
        for ev in events {
            if ev.session_id.as_deref() != Some(self.session_id.as_str()) {
                continue;
            }
            match ev.method.as_str() {
                "Runtime.consoleAPICalled" => {
                    let raw_level = ev.params["type"].as_str().unwrap_or("info");
                    let level = match raw_level {
                        "error" | "assert" => "error",
                        "warning" => "warning",
                        _ => "info",
                    };
                    let text = ev.params["args"]
                        .as_array()
                        .map(|args| {
                            args.iter()
                                .filter_map(|a| {
                                    a.get("value")
                                        .and_then(|v| {
                                            v.as_str().map(str::to_owned).or_else(|| {
                                                if v.is_null() {
                                                    None
                                                } else {
                                                    Some(v.to_string())
                                                }
                                            })
                                        })
                                        .or_else(|| {
                                            a.get("description")
                                                .and_then(Value::as_str)
                                                .map(str::to_owned)
                                        })
                                })
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    if !text.is_empty() {
                        self.console.push(ConsoleEntry {
                            level: level.to_owned(),
                            text,
                        });
                    }
                }
                "Runtime.exceptionThrown" => {
                    let details = &ev.params["exceptionDetails"];
                    let text = details["exception"]["description"]
                        .as_str()
                        .or_else(|| details["text"].as_str())
                        .unwrap_or("uncaught exception")
                        .to_owned();
                    self.console.push(ConsoleEntry {
                        level: "error".to_owned(),
                        text,
                    });
                }
                "Log.entryAdded" => {
                    let entry = &ev.params["entry"];
                    let level = entry["level"].as_str().unwrap_or("info");
                    let text = entry["text"].as_str().unwrap_or_default();
                    let url = entry["url"].as_str().unwrap_or_default();
                    // Ignore automatic browser /favicon.ico 404 probes on local dev servers.
                    let is_favicon_probe = url.ends_with("/favicon.ico") && text.contains("404");
                    if !text.is_empty() && !is_favicon_probe {
                        self.console.push(ConsoleEntry {
                            level: if level == "error" {
                                "error".to_owned()
                            } else {
                                level.to_owned()
                            },
                            text: text.to_owned(),
                        });
                    }
                }
                "Network.responseReceived" => {
                    let resp = &ev.params["response"];
                    let url = resp["url"].as_str().unwrap_or_default().to_owned();
                    let status = resp["status"].as_u64().unwrap_or(0) as u16;
                    let resource_type = ev.params["type"]
                        .as_str()
                        .unwrap_or("other")
                        .to_ascii_lowercase();
                    if !url.is_empty() {
                        self.network.push(NetworkEntry {
                            method: "GET".to_owned(),
                            url,
                            status,
                            resource_type,
                            request_headers: Vec::new(),
                        });
                    }
                }
                "Network.loadingFailed" => {
                    let err = ev.params["errorText"].as_str().unwrap_or("load failed");
                    let rtype = ev.params["type"]
                        .as_str()
                        .unwrap_or("other")
                        .to_ascii_lowercase();
                    self.network.push(NetworkEntry {
                        method: "GET".to_owned(),
                        url: format!("failed:{err}"),
                        status: 0,
                        resource_type: rtype,
                        request_headers: Vec::new(),
                    });
                }
                "Page.frameNavigated" if ev.params["frame"]["parentId"].is_null() => {
                    if let Some(u) = ev.params["frame"]["url"].as_str() {
                        if u != self.url {
                            self.url = u.to_owned();
                            self.document_seq += 1;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn drain_cdp(&mut self) {
        let events = self.cdp.drain_events(Duration::from_millis(20));
        self.ingest(events);
    }

    fn shutdown(mut self) {
        let _ = self.cdp.send(
            None,
            "Target.closeTarget",
            json!({"targetId": self.target_id}),
        );
        let _ = self.cdp.send(None, "Browser.close", json!({}));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug, Default)]
struct HeadlessState {
    next_tab: u64,
    tabs: HashMap<String, HeadlessTab>,
}

/// Headless Chromium backend implementing [`BrowserBackend`].
#[derive(Debug, Clone)]
pub struct HeadlessChromiumBackend {
    binary: Option<PathBuf>,
    state: Arc<Mutex<HeadlessState>>,
}

impl HeadlessChromiumBackend {
    /// Auto-detects an installed Chromium/Chrome executable.
    pub fn auto() -> Self {
        Self::with_binary(find_chromium_binary())
    }

    /// Creates a backend pinned to a specific executable (or `None` when unavailable).
    pub fn with_binary(binary: Option<PathBuf>) -> Self {
        HeadlessChromiumBackend {
            binary,
            state: Arc::new(Mutex::new(HeadlessState::default())),
        }
    }

    /// The resolved Chromium/Chrome executable path, if present on this host.
    pub fn binary(&self) -> Option<&Path> {
        self.binary.as_deref()
    }

    fn with_tab<T>(&self, tab: &str, f: impl FnOnce(&mut HeadlessTab) -> Result<T>) -> Result<T> {
        let mut st = lock(&self.state);
        let t = st
            .tabs
            .get_mut(tab)
            .ok_or_else(|| CuError::not_found("headless tab is closed"))?;
        f(t)
    }

    fn eval_in_tab(t: &mut HeadlessTab, expression: &str, await_promise: bool) -> Result<Value> {
        let res = t.cdp.send(
            Some(&t.session_id),
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": await_promise,
            }),
        )?;
        t.drain_cdp();
        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc["exception"]["description"]
                .as_str()
                .or_else(|| exc["text"].as_str())
                .unwrap_or("page script threw an exception");
            return Err(CuError::internal(format!("headless eval error: {msg}")));
        }
        Ok(res["result"]["value"].clone())
    }
}

impl Drop for HeadlessState {
    fn drop(&mut self) {
        for (_, tab) in self.tabs.drain() {
            tab.shutdown();
        }
    }
}

fn wait_for_devtools_port(profile_dir: &Path, child: &mut Child) -> Result<String> {
    let port_file = profile_dir.join("DevToolsActivePort");
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    loop {
        if let Ok(raw) = std::fs::read_to_string(&port_file) {
            let mut lines = raw.lines();
            if let (Some(port_s), Some(ws_path)) = (lines.next(), lines.next()) {
                if let Ok(port) = port_s.trim().parse::<u16>() {
                    let path = ws_path.trim();
                    if port >= 1024 && path.starts_with('/') {
                        return Ok(format!("ws://127.0.0.1:{port}{path}"));
                    }
                }
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(CuError::unavailable(format!(
                "headless browser exited before opening CDP ({status})"
            )));
        }
        if Instant::now() >= deadline {
            return Err(CuError::unavailable(
                "timed out waiting for headless browser DevToolsActivePort",
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[..8] != PNG_SIG {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((w, h))
}

const SNAPSHOT_JS: &str = r##"(() => {
  const sel = 'button, a[href], input:not([type="hidden"]), select, textarea, [role="button"], [role="link"], [role="textbox"], [role="combobox"], [role="checkbox"], [role="radio"]';
  const nodes = [];
  let idx = 0;
  for (const el of Array.from(document.querySelectorAll(sel)).slice(0, 200)) {
    const st = window.getComputedStyle(el);
    if (st.display === 'none') continue;
    idx += 1;
    const nodeId = 'n' + idx;
    el.setAttribute('data-tamma-node', nodeId);
    const tag = el.tagName.toLowerCase();
    const role = el.getAttribute('role') || (
      tag === 'a' ? 'link' :
      tag === 'button' ? 'button' :
      tag === 'select' ? 'combobox' :
      tag === 'textarea' ? 'textbox' :
      tag === 'input' ? (
        el.type === 'checkbox' ? 'checkbox' :
        el.type === 'radio' ? 'radio' :
        (el.type === 'submit' || el.type === 'button') ? 'button' : 'textbox'
      ) : tag
    );
    let labelText = '';
    if (el.id) {
      const lbl = document.querySelector(`label[for="${CSS.escape(el.id)}"]`);
      if (lbl) labelText = (lbl.innerText || lbl.textContent || '').trim();
    }
    const name = (
      el.getAttribute('aria-label') ||
      labelText ||
      el.innerText ||
      el.textContent ||
      el.getAttribute('placeholder') ||
      el.getAttribute('title') ||
      el.getAttribute('name') ||
      ''
    ).trim().slice(0, 160);
    const value = (tag === 'input' || tag === 'textarea' || tag === 'select')
      ? String(el.value ?? '')
      : null;
    nodes.push({
      node_id: nodeId,
      role,
      name,
      value,
      input_type: tag === 'input' ? (el.getAttribute('type') || 'text') : null,
      autocomplete: el.getAttribute('autocomplete') || null,
      field_name: (el.getAttribute('name') || el.id || name).toLowerCase(),
    });
  }
  return nodes;
})()"##;

impl BrowserBackend for HeadlessChromiumBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::HeadlessChromium
    }

    fn capabilities(&self) -> BackendCapabilities {
        let available = self.binary.as_ref().is_some_and(|p| p.is_file());
        BackendCapabilities {
            backend: BackendKind::HeadlessChromium,
            available,
            headless: true,
            reason: (!available).then(|| {
                "no Chromium-based browser binary was found for headless execution".to_owned()
            }),
            supported: if available {
                vec![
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
                ]
            } else {
                Vec::new()
            },
            persistent_profiles: false,
            passkeys: PasskeySupport::Unsupported,
        }
    }

    fn open_tab(&self, target: TabTarget<'_>) -> Result<String> {
        let bin = self
            .binary
            .as_ref()
            .filter(|p| p.is_file())
            .ok_or_else(|| {
                CuError::unavailable(
                    "no Chromium-based browser binary was found for headless execution",
                )
            })?;
        let profile = match target {
            TabTarget::Profile(h) => h,
            TabTarget::External { .. } => {
                return Err(CuError::invalid(
                    "headless browser sessions never attach to an external tab",
                ));
            }
        };
        if profile.kind != ProfileKind::Ephemeral {
            return Err(CuError::invalid(
                "headless browser sessions require an ephemeral profile",
            ));
        }

        let viewport = DEFAULT_VIEWPORT;
        let args = headless_launch_args(&profile.dir, viewport);
        let mut child = Command::new(bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| CuError::unavailable(format!("failed to launch headless browser: {e}")))?;

        let ws_url = match wait_for_devtools_port(&profile.dir, &mut child) {
            Ok(url) => url,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        let mut cdp = match CdpClient::connect(&ws_url, STARTUP_TIMEOUT) {
            Ok(c) => c,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        let setup = (|| -> Result<(String, String)> {
            let created = cdp.send(None, "Target.createTarget", json!({"url": "about:blank"}))?;
            let target_id = created["targetId"]
                .as_str()
                .ok_or_else(|| CuError::internal("CDP Target.createTarget missing targetId"))?
                .to_owned();
            let attached = cdp.send(
                None,
                "Target.attachToTarget",
                json!({"targetId": target_id, "flatten": true}),
            )?;
            let session_id = attached["sessionId"]
                .as_str()
                .ok_or_else(|| CuError::internal("CDP Target.attachToTarget missing sessionId"))?
                .to_owned();
            cdp.send(Some(&session_id), "Page.enable", json!({}))?;
            cdp.send(Some(&session_id), "Runtime.enable", json!({}))?;
            cdp.send(Some(&session_id), "Log.enable", json!({}))?;
            cdp.send(Some(&session_id), "Network.enable", json!({}))?;
            cdp.send(
                Some(&session_id),
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": viewport.width,
                    "height": viewport.height,
                    "deviceScaleFactor": viewport.scale_factor,
                    "mobile": viewport.mobile,
                }),
            )?;
            Ok((target_id, session_id))
        })();

        let (target_id, session_id) = match setup {
            Ok(pair) => pair,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        let mut st = lock(&self.state);
        st.next_tab += 1;
        let tab_id = format!("headless-tab-{}", st.next_tab);
        st.tabs.insert(
            tab_id.clone(),
            HeadlessTab {
                child,
                cdp,
                session_id,
                target_id,
                url: "about:blank".to_owned(),
                document_seq: 1,
                viewport,
                console: Vec::new(),
                network: Vec::new(),
            },
        );
        Ok(tab_id)
    }

    fn close_tab(&self, tab: &str) {
        if let Some(t) = lock(&self.state).tabs.remove(tab) {
            t.shutdown();
        }
    }

    fn document(&self, tab: &str) -> Result<DocumentInfo> {
        self.with_tab(tab, |t| {
            t.drain_cdp();
            Ok(DocumentInfo {
                url: t.url.clone(),
                document_id: format!("{tab}#doc{}", t.document_seq),
                origin: origin_of(&t.url),
            })
        })
    }

    fn navigate(&self, tab: &str, url: &str) -> Result<DocumentInfo> {
        self.with_tab(tab, |t| {
            t.console.clear();
            t.network.clear();
            let nav = t
                .cdp
                .send(Some(&t.session_id), "Page.navigate", json!({"url": url}))?;
            if let Some(err_text) = nav.get("errorText").and_then(Value::as_str) {
                return Err(CuError::unavailable(format!(
                    "navigation failed: {err_text}"
                )));
            }
            let (loaded, events) =
                t.cdp
                    .wait_for_event(&t.session_id, "Page.loadEventFired", NAV_TIMEOUT);
            t.ingest(events);
            if !loaded {
                // Fallback: verify readyState in case load fired synchronously before wait.
                let ready = Self::eval_in_tab(t, "document.readyState", false)?;
                if ready.as_str() != Some("complete") && ready.as_str() != Some("interactive") {
                    return Err(CuError::unavailable(format!(
                        "page load timed out for {}",
                        crate::redact::strip_url_credentials(url)
                    )));
                }
            }
            // Wait one animation frame + microtask settle so layout & images stabilize.
            let _ = Self::eval_in_tab(
                t,
                "new Promise(r => requestAnimationFrame(() => setTimeout(r, 50)))",
                true,
            );
            t.drain_cdp();
            let current_url = Self::eval_in_tab(t, "window.location.href", false)?
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| url.to_owned());
            t.url = current_url;
            t.document_seq += 1;
            Ok(DocumentInfo {
                url: t.url.clone(),
                document_id: format!("{tab}#doc{}", t.document_seq),
                origin: origin_of(&t.url),
            })
        })
    }

    fn snapshot(&self, tab: &str) -> Result<Vec<DomNode>> {
        self.with_tab(tab, |t| {
            let val = Self::eval_in_tab(t, SNAPSHOT_JS, false)?;
            let arr = val.as_array().cloned().unwrap_or_default();
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(DomNode {
                    node_id: item["node_id"].as_str().unwrap_or_default().to_owned(),
                    role: item["role"].as_str().unwrap_or("generic").to_owned(),
                    name: item["name"].as_str().unwrap_or_default().to_owned(),
                    value: item["value"].as_str().map(str::to_owned),
                    input_type: item["input_type"].as_str().map(str::to_owned),
                    autocomplete: item["autocomplete"].as_str().map(str::to_owned),
                    field_name: item["field_name"].as_str().unwrap_or_default().to_owned(),
                });
            }
            Ok(out)
        })
    }

    fn click(&self, tab: &str, node: &str) -> Result<()> {
        let node_json =
            serde_json::to_string(node).map_err(|_| CuError::invalid("invalid node identifier"))?;
        let script = format!(
            r#"(async () => {{
                const el = document.querySelector('[data-tamma-node=' + JSON.stringify({node_json}) + ']');
                if (!el) return {{ ok: false, reason: 'element not found' }};
                el.scrollIntoView({{ block: 'center', inline: 'center' }});
                el.focus();
                el.click();
                await new Promise(r => requestAnimationFrame(() => setTimeout(r, 60)));
                return {{ ok: true, href: window.location.href }};
            }})()"#
        );
        self.with_tab(tab, |t| {
            let res = Self::eval_in_tab(t, &script, true)?;
            if res["ok"] != true {
                return Err(CuError::not_found(
                    res["reason"].as_str().unwrap_or("element not found"),
                ));
            }
            if let Some(href) = res["href"].as_str() {
                if href != t.url {
                    t.url = href.to_owned();
                    t.document_seq += 1;
                }
            }
            t.drain_cdp();
            Ok(())
        })
    }

    fn type_text(&self, tab: &str, node: &str, text: &str) -> Result<()> {
        let node_json =
            serde_json::to_string(node).map_err(|_| CuError::invalid("invalid node identifier"))?;
        let text_json =
            serde_json::to_string(text).map_err(|_| CuError::invalid("invalid input text"))?;
        let script = format!(
            r#"(() => {{
                const el = document.querySelector('[data-tamma-node=' + JSON.stringify({node_json}) + ']');
                if (!el) return {{ ok: false, reason: 'element not found' }};
                el.focus();
                el.value = {text_json};
                el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                return {{ ok: true }};
            }})()"#
        );
        self.with_tab(tab, |t| {
            let res = Self::eval_in_tab(t, &script, false)?;
            if res["ok"] != true {
                return Err(CuError::not_found(
                    res["reason"].as_str().unwrap_or("element not found"),
                ));
            }
            t.drain_cdp();
            Ok(())
        })
    }

    fn select(&self, tab: &str, node: &str, value: &str) -> Result<()> {
        self.type_text(tab, node, value)
    }

    fn screenshot(&self, tab: &str) -> Result<ScreenshotInfo> {
        self.capture_screenshot_png(tab).map(|c| c.info)
    }

    fn capture_screenshot_png(&self, tab: &str) -> Result<ScreenshotCapture> {
        self.with_tab(tab, |t| {
            let res = t.cdp.send(
                Some(&t.session_id),
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "fromSurface": true,
                }),
            )?;
            let b64 = res["data"]
                .as_str()
                .ok_or_else(|| CuError::internal("CDP screenshot missing data"))?;
            let png_bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| CuError::internal(format!("invalid screenshot base64: {e}")))?;
            let (width, height) = png_dimensions(&png_bytes).unwrap_or((
                t.viewport.width * t.viewport.scale_factor,
                t.viewport.height * t.viewport.scale_factor,
            ));
            let digest = hex::encode(Sha256::digest(&png_bytes));
            let info = ScreenshotInfo {
                width,
                height,
                bytes: png_bytes.len(),
                digest,
            };
            Ok(ScreenshotCapture { info, png_bytes })
        })
    }

    fn evaluate_json(&self, tab: &str, script: &str) -> Result<Value> {
        self.with_tab(tab, |t| Self::eval_in_tab(t, script, true))
    }

    fn console(&self, tab: &str) -> Result<Vec<ConsoleEntry>> {
        self.with_tab(tab, |t| {
            t.drain_cdp();
            Ok(t.console.clone())
        })
    }

    fn network(&self, tab: &str) -> Result<Vec<NetworkEntry>> {
        self.with_tab(tab, |t| {
            t.drain_cdp();
            Ok(t.network.clone())
        })
    }

    fn set_viewport(&self, tab: &str, v: &Viewport) -> Result<()> {
        self.with_tab(tab, |t| {
            t.cdp.send(
                Some(&t.session_id),
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": v.width,
                    "height": v.height,
                    "deviceScaleFactor": v.scale_factor,
                    "mobile": v.mobile,
                }),
            )?;
            t.viewport = *v;
            Ok(())
        })
    }

    fn set_appearance(&self, tab: &str, a: Appearance) -> Result<()> {
        let value = match a {
            Appearance::Light => "light",
            Appearance::Dark => "dark",
            Appearance::System => "",
        };
        self.with_tab(tab, |t| {
            t.cdp.send(
                Some(&t.session_id),
                "Emulation.setEmulatedMedia",
                json!({
                    "features": [{"name": "prefers-color-scheme", "value": value}]
                }),
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_args_are_strictly_headless_loopback_and_ephemeral() {
        let profile = Path::new("/tmp/tamma-ephemeral-test");
        let args = headless_launch_args(profile, DEFAULT_VIEWPORT);
        assert!(
            args.iter().any(|a| a == "--headless=new"),
            "must launch with --headless=new (no visible window): {args:?}"
        );
        assert!(
            args.iter()
                .any(|a| a == "--remote-debugging-address=127.0.0.1"),
            "must bind CDP to loopback only"
        );
        assert!(
            args.iter().any(|a| a == "--remote-debugging-port=0"),
            "must use ephemeral port"
        );
        assert!(
            args.iter()
                .any(|a| a == &format!("--user-data-dir={}", profile.display())),
            "must isolate profile directory"
        );
    }

    #[test]
    fn unavailable_backend_reports_honestly_and_stays_headless() {
        let backend = HeadlessChromiumBackend::with_binary(None);
        let caps = backend.capabilities();
        assert_eq!(caps.backend, BackendKind::HeadlessChromium);
        assert!(!caps.available);
        assert!(caps.headless);
        assert!(!caps.persistent_profiles);
        assert!(caps.reason.is_some());
    }
}
