//! The device backend contract shared by CoreSimulator, remote-Mac SSH, adb and the
//! deterministic in-memory backend.

use std::fmt::Debug;

use serde::{Deserialize, Serialize};

use super::frames::{Frame, Orientation};
use crate::error::{CuError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Ios,
    Android,
}

/// A discoverable device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceDescriptor {
    pub host_id: String,
    pub device_id: String,
    pub name: String,
    pub platform: Platform,
    pub state: String,
    pub backend: String,
}

/// Capture state of an opened device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CaptureState {
    Streaming,
    Unavailable { reason: String },
    Denied { reason: String },
}

/// What `open` learned about the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenedDevice {
    pub generation: u64,
    pub orientation: Orientation,
    pub width: u32,
    pub height: u32,
    pub capture: CaptureState,
}

/// Asynchronous facts from the device / transport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "signal", rename_all = "snake_case")]
pub enum DeviceSignal {
    Rotated {
        orientation: Orientation,
        width: u32,
        height: u32,
    },
    Disconnected {
        reason: String,
    },
    /// A different device instance now answers to the same id (serial / UDID reuse).
    Replaced {
        generation: u64,
    },
    CaptureDenied {
        reason: String,
    },
    CaptureRestored,
    /// Remote transport loss (SSH).
    LinkLost {
        reason: String,
    },
}

/// A semantic UI element in device coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UiElement {
    pub element_id: String,
    pub role: String,
    pub label: String,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl UiElement {
    pub fn center(&self) -> (u32, u32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }
}

/// Capability report for a backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceCapabilities {
    pub backend: String,
    pub host_id: String,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub frames: bool,
    pub snapshot: bool,
    pub input: bool,
    pub deep_link: bool,
    pub screenshot: bool,
    pub recording: bool,
}

/// Screenshot metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceScreenshot {
    pub bytes: usize,
    pub digest: String,
}

fn unsupported<T>(backend: &str, op: &str) -> Result<T> {
    Err(CuError::unsupported(format!(
        "{backend} does not support `{op}` on this host; use the one-click pop-out"
    )))
}

/// A device backend.
pub trait DeviceBackend: Send + Sync + Debug {
    fn name(&self) -> String;
    fn host_id(&self) -> String;
    fn capabilities(&self) -> DeviceCapabilities;
    fn list(&self) -> Result<Vec<DeviceDescriptor>>;
    fn open(&self, device_id: &str) -> Result<OpenedDevice>;
    /// Drains new frames and signals for a device.
    fn poll(&self, _device_id: &str) -> (Vec<Frame>, Vec<DeviceSignal>) {
        (Vec::new(), Vec::new())
    }
    /// Transport latency (remote hosts).
    fn link_latency_ms(&self) -> Option<u64> {
        None
    }
    fn snapshot(&self, _device_id: &str) -> Result<Vec<UiElement>> {
        unsupported(&self.name(), "snapshot")
    }
    fn tap(&self, _device_id: &str, _x: u32, _y: u32) -> Result<()> {
        unsupported(&self.name(), "tap")
    }
    fn swipe(&self, _device_id: &str, _from: (u32, u32), _to: (u32, u32), _ms: u32) -> Result<()> {
        unsupported(&self.name(), "swipe")
    }
    fn type_text(&self, _device_id: &str, _text: &str) -> Result<()> {
        unsupported(&self.name(), "type")
    }
    fn deep_link(&self, _device_id: &str, _url: &str) -> Result<()> {
        unsupported(&self.name(), "deep_link")
    }
    fn screenshot(&self, _device_id: &str) -> Result<DeviceScreenshot> {
        unsupported(&self.name(), "screenshot")
    }
    fn set_recording(&self, _device_id: &str, _on: bool) -> Result<()> {
        unsupported(&self.name(), "recording")
    }
    fn close(&self, _device_id: &str) {}
}

/// Validates a deep link: a URL scheme followed by printable, shell-inert characters.
pub fn validate_deep_link(url: &str) -> Result<()> {
    let Some((scheme, rest)) = url.split_once(':') else {
        return Err(CuError::invalid("deep links need a URL scheme"));
    };
    let scheme_ok = !scheme.is_empty()
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    let lower = scheme.to_ascii_lowercase();
    let rest_ok = !rest.is_empty()
        && url.len() <= 2048
        && url
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'\'' | b'"' | b'`' | b'\\'));
    if !scheme_ok || !rest_ok || matches!(lower.as_str(), "javascript" | "file" | "data") {
        return Err(CuError::invalid(
            "deep links must be printable URLs without quotes or backslashes (no javascript:, file: or data:)",
        ));
    }
    Ok(())
}
