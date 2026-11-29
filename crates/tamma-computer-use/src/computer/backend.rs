//! The native desktop adapter contract (AXUIElement / IUIAutomation / AT-SPI2 for semantics,
//! ScreenCaptureKit / WGC / PipeWire for window capture, CGEvent / SendInput / portals for
//! input). The daemon only brokers; adapters live in the Desktop user-session broker.

use std::fmt::Debug;

use serde::{Deserialize, Serialize};

use crate::error::{CuError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterKind {
    MacosAx,
    WindowsUia,
    LinuxAtspi,
    Fake,
    Unattached,
}

/// A process bound to its start identity (PID reuse cannot alias a lease).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProcessInstance {
    pub pid: u32,
    pub start_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowRole {
    Standard,
    Dialog,
    Sheet,
    SecurePrompt,
    Overlay,
    SystemUi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn center(&self) -> (i32, i32) {
        (
            self.x + i32::try_from(self.width / 2).unwrap_or(0),
            self.y + i32::try_from(self.height / 2).unwrap_or(0),
        )
    }
}

/// One top-level window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub window_id: u64,
    pub process: ProcessInstance,
    /// Bundle id / AppUserModelID / desktop file id. Empty means unknown identity.
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub role: WindowRole,
    pub bounds: Rect,
    pub on_screen: bool,
    /// The OS reports secure event input (e.g. a password field has focus).
    pub secure_input_active: bool,
}

/// One accessibility element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxElement {
    pub element_id: String,
    pub role: String,
    pub label: String,
    pub value: Option<String>,
    /// `AXSecureTextField` / `IsPassword` / `ATSPI_STATE_...` secure text.
    pub secure: bool,
    pub enabled: bool,
    pub bounds: Rect,
}

/// A fresh frame of one approved window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WindowFrame {
    pub window_id: u64,
    pub seq: u64,
    pub width: u32,
    pub height: u32,
}

/// What lies under a point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HitTest {
    pub window_id: u64,
    pub element_id: Option<String>,
    pub occluded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AxAction {
    Press,
    SetValue(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    Click { x: i32, y: i32 },
    Key { key: String, modifiers: Vec<String> },
    Scroll { dx: i32, dy: i32 },
}

/// Hooks a host must provide before any control is granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SafetyHooks {
    pub kill_switch: bool,
    pub pause_on_human_input: bool,
    pub capture_boundary: bool,
}

impl SafetyHooks {
    pub fn complete(&self) -> bool {
        self.kill_switch && self.pause_on_human_input && self.capture_boundary
    }
}

/// Human / environment facts observed by the adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "signal", rename_all = "snake_case")]
pub enum HumanSignal {
    MouseMoved {
        x: i32,
        y: i32,
    },
    KeyPressed,
    /// The global `⌘⇧Esc` (or platform equivalent) hotkey.
    KillSwitch,
    AppRestarted {
        pid: u32,
    },
    ScreenLocked,
    ObserverLost,
}

/// A native desktop adapter.
pub trait DesktopBackend: Send + Sync + Debug {
    fn adapter(&self) -> AdapterKind;
    /// `Err(reason)` when permissions (Accessibility, Screen Recording) or the adapter are
    /// missing.
    fn availability(&self) -> std::result::Result<(), String>;
    fn safety_hooks(&self) -> SafetyHooks;
    /// True for an isolated VM / container desktop.
    fn isolated(&self) -> bool {
        false
    }
    fn windows(&self) -> Result<Vec<WindowInfo>>;
    fn focused_window(&self) -> Result<Option<u64>>;
    fn ax_tree(&self, window_id: u64) -> Result<Vec<AxElement>>;
    fn capture(&self, window_id: u64) -> Result<WindowFrame>;
    fn hit_test(&self, window_id: u64, x: i32, y: i32) -> Result<HitTest>;
    fn perform(&self, window_id: u64, element_id: &str, action: &AxAction) -> Result<()>;
    fn inject(&self, window_id: u64, event: &InputEvent) -> Result<()>;
    /// Releases every synthetic pressed key / modifier / button; returns what was released.
    fn release_all(&self) -> Result<Vec<String>>;
    fn poll_human(&self) -> Vec<HumanSignal>;
}

/// The production default until the Desktop broker attaches: control is withheld because the
/// kill, pause and capture hooks are not present in the daemon process.
#[derive(Debug, Clone, Default)]
pub struct UnattachedDesktop;

const UNATTACHED: &str = "native accessibility and input run in the Desktop user-session broker (AXUIElement + ScreenCaptureKit + CGEvent on macOS, IUIAutomation + WGC + SendInput on Windows, AT-SPI2 + portals on Linux), which is not attached";

impl DesktopBackend for UnattachedDesktop {
    fn adapter(&self) -> AdapterKind {
        AdapterKind::Unattached
    }
    fn availability(&self) -> std::result::Result<(), String> {
        Err(UNATTACHED.to_owned())
    }
    fn safety_hooks(&self) -> SafetyHooks {
        SafetyHooks {
            kill_switch: false,
            pause_on_human_input: false,
            capture_boundary: false,
        }
    }
    fn windows(&self) -> Result<Vec<WindowInfo>> {
        Err(CuError::unavailable(UNATTACHED))
    }
    fn focused_window(&self) -> Result<Option<u64>> {
        Err(CuError::unavailable(UNATTACHED))
    }
    fn ax_tree(&self, _w: u64) -> Result<Vec<AxElement>> {
        Err(CuError::unavailable(UNATTACHED))
    }
    fn capture(&self, _w: u64) -> Result<WindowFrame> {
        Err(CuError::unavailable(UNATTACHED))
    }
    fn hit_test(&self, _w: u64, _x: i32, _y: i32) -> Result<HitTest> {
        Err(CuError::unavailable(UNATTACHED))
    }
    fn perform(&self, _w: u64, _e: &str, _a: &AxAction) -> Result<()> {
        Err(CuError::unavailable(UNATTACHED))
    }
    fn inject(&self, _w: u64, _e: &InputEvent) -> Result<()> {
        Err(CuError::unavailable(UNATTACHED))
    }
    fn release_all(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    fn poll_human(&self) -> Vec<HumanSignal> {
        Vec::new()
    }
}
