//! Deterministic in-memory device backend and SSH link for tests and demos.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::backend::*;
use super::frames::{Frame, FrameMeta, Orientation};
use super::platforms::SshLink;
use crate::audit::lock;
use crate::error::{CuError, Result};
use crate::exec::Output;

#[derive(Debug)]
struct FakeDevice {
    name: String,
    generation: u64,
    orientation: Orientation,
    width: u32,
    height: u32,
    frames: VecDeque<Frame>,
    signals: VecDeque<DeviceSignal>,
}

/// One recorded input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeInput {
    Tap(String, u32, u32),
    Swipe(String, (u32, u32), (u32, u32)),
    Type(String, usize),
    DeepLink(String, String),
}

#[derive(Debug, Default)]
struct State {
    devices: HashMap<String, FakeDevice>,
    inputs: Vec<FakeInput>,
    recording: HashMap<String, bool>,
}

/// The fake backend; clones share state.
#[derive(Debug, Clone)]
pub struct FakeDeviceBackend {
    name: String,
    host_id: String,
    platform: Platform,
    state: Arc<Mutex<State>>,
    link_latency: Arc<AtomicU64>,
}

impl FakeDeviceBackend {
    pub fn new(name: &str, host_id: &str, platform: Platform) -> Self {
        FakeDeviceBackend {
            name: name.to_owned(),
            host_id: host_id.to_owned(),
            platform,
            state: Arc::new(Mutex::new(State::default())),
            link_latency: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn add_device(&self, device_id: &str, name: &str, width: u32, height: u32) {
        lock(&self.state).devices.insert(
            device_id.to_owned(),
            FakeDevice {
                name: name.to_owned(),
                generation: 1,
                orientation: Orientation::Portrait,
                width,
                height,
                frames: VecDeque::new(),
                signals: VecDeque::new(),
            },
        );
    }

    /// Queues a frame produced by the device's current (or a given) generation/orientation.
    pub fn push_frame(&self, device_id: &str, seq: u64, timestamp_ms: u64) {
        let mut st = lock(&self.state);
        if let Some(d) = st.devices.get_mut(device_id) {
            let meta = FrameMeta {
                generation: d.generation,
                seq,
                orientation: d.orientation,
                width: d.width,
                height: d.height,
                timestamp_ms,
            };
            d.frames.push_back(Frame {
                meta,
                bytes: (d.width * d.height * 4) as usize,
            });
        }
    }

    /// Queues an arbitrary (possibly stale) frame.
    pub fn push_raw_frame(&self, device_id: &str, meta: FrameMeta) {
        if let Some(d) = lock(&self.state).devices.get_mut(device_id) {
            d.frames.push_back(Frame { meta, bytes: 1024 });
        }
    }

    /// Rotates the device: subsequent frames carry the new orientation and swapped size.
    pub fn rotate(&self, device_id: &str, orientation: Orientation) {
        if let Some(d) = lock(&self.state).devices.get_mut(device_id) {
            let portrait = matches!(
                orientation,
                Orientation::Portrait | Orientation::PortraitUpsideDown
            );
            let (short, long) = (d.width.min(d.height), d.width.max(d.height));
            d.orientation = orientation;
            (d.width, d.height) = if portrait {
                (short, long)
            } else {
                (long, short)
            };
            d.signals.push_back(DeviceSignal::Rotated {
                orientation,
                width: d.width,
                height: d.height,
            });
        }
    }

    pub fn signal(&self, device_id: &str, signal: DeviceSignal) {
        if let Some(d) = lock(&self.state).devices.get_mut(device_id) {
            if let DeviceSignal::Replaced { generation } = &signal {
                d.generation = *generation;
            }
            d.signals.push_back(signal);
        }
    }

    pub fn set_link_latency(&self, ms: u64) {
        self.link_latency.store(ms, Ordering::SeqCst);
    }

    pub fn inputs(&self) -> Vec<FakeInput> {
        lock(&self.state).inputs.clone()
    }

    fn with<T>(&self, device_id: &str, f: impl FnOnce(&mut FakeDevice) -> T) -> Result<T> {
        let mut st = lock(&self.state);
        st.devices
            .get_mut(device_id)
            .map(f)
            .ok_or_else(|| CuError::not_found("unknown device"))
    }

    fn record(&self, input: FakeInput) {
        lock(&self.state).inputs.push(input);
    }
}

impl DeviceBackend for FakeDeviceBackend {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn host_id(&self) -> String {
        self.host_id.clone()
    }

    fn capabilities(&self) -> DeviceCapabilities {
        DeviceCapabilities {
            backend: self.name.clone(),
            host_id: self.host_id.clone(),
            available: true,
            reason: None,
            frames: true,
            snapshot: true,
            input: true,
            deep_link: true,
            screenshot: true,
            recording: true,
        }
    }

    fn list(&self) -> Result<Vec<DeviceDescriptor>> {
        let st = lock(&self.state);
        let mut out: Vec<DeviceDescriptor> = st
            .devices
            .iter()
            .map(|(id, d)| DeviceDescriptor {
                host_id: self.host_id.clone(),
                device_id: id.clone(),
                name: d.name.clone(),
                platform: self.platform,
                state: "booted".to_owned(),
                backend: self.name.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.device_id.cmp(&b.device_id));
        Ok(out)
    }

    fn open(&self, device_id: &str) -> Result<OpenedDevice> {
        self.with(device_id, |d| OpenedDevice {
            generation: d.generation,
            orientation: d.orientation,
            width: d.width,
            height: d.height,
            capture: CaptureState::Streaming,
        })
    }

    fn poll(&self, device_id: &str) -> (Vec<Frame>, Vec<DeviceSignal>) {
        self.with(device_id, |d| {
            (d.frames.drain(..).collect(), d.signals.drain(..).collect())
        })
        .unwrap_or_default()
    }

    fn link_latency_ms(&self) -> Option<u64> {
        match self.link_latency.load(Ordering::SeqCst) {
            0 => None,
            ms => Some(ms),
        }
    }

    fn snapshot(&self, device_id: &str) -> Result<Vec<UiElement>> {
        self.with(device_id, |d| {
            let w = d.width;
            vec![
                UiElement {
                    element_id: "login".into(),
                    role: "button".into(),
                    label: "Log in".into(),
                    x: w / 4,
                    y: 100,
                    width: w / 2,
                    height: 44,
                },
                UiElement {
                    element_id: "search".into(),
                    role: "search_field".into(),
                    label: "Search".into(),
                    x: 16,
                    y: 40,
                    width: w.saturating_sub(32),
                    height: 36,
                },
            ]
        })
    }

    fn tap(&self, device_id: &str, x: u32, y: u32) -> Result<()> {
        self.with(device_id, |_| ())?;
        self.record(FakeInput::Tap(device_id.to_owned(), x, y));
        Ok(())
    }

    fn swipe(&self, device_id: &str, from: (u32, u32), to: (u32, u32), _ms: u32) -> Result<()> {
        self.with(device_id, |_| ())?;
        self.record(FakeInput::Swipe(device_id.to_owned(), from, to));
        Ok(())
    }

    fn type_text(&self, device_id: &str, text: &str) -> Result<()> {
        self.with(device_id, |_| ())?;
        self.record(FakeInput::Type(device_id.to_owned(), text.chars().count()));
        Ok(())
    }

    fn deep_link(&self, device_id: &str, url: &str) -> Result<()> {
        validate_deep_link(url)?;
        self.with(device_id, |_| ())?;
        self.record(FakeInput::DeepLink(device_id.to_owned(), url.to_owned()));
        Ok(())
    }

    fn screenshot(&self, device_id: &str) -> Result<DeviceScreenshot> {
        self.with(device_id, |d| DeviceScreenshot {
            bytes: (d.width * d.height) as usize,
            digest: format!("fake-{}x{}-{:?}", d.width, d.height, d.orientation),
        })
    }

    fn set_recording(&self, device_id: &str, on: bool) -> Result<()> {
        self.with(device_id, |_| ())?;
        lock(&self.state).recording.insert(device_id.to_owned(), on);
        Ok(())
    }
}

/// A controllable SSH link.
#[derive(Debug, Clone)]
pub struct FakeSshLink {
    identity: Arc<Mutex<String>>,
    alive: Arc<AtomicBool>,
    pub simctl_json: Arc<Mutex<String>>,
    calls: Arc<Mutex<Vec<Vec<String>>>>,
}

impl FakeSshLink {
    pub fn new(identity: &str) -> Self {
        FakeSshLink {
            identity: Arc::new(Mutex::new(identity.to_owned())),
            alive: Arc::new(AtomicBool::new(true)),
            simctl_json: Arc::new(Mutex::new(String::from(r#"{"devices":{}}"#))),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn set_alive(&self, alive: bool) {
        self.alive.store(alive, Ordering::SeqCst);
    }

    pub fn set_identity(&self, identity: &str) {
        *lock(&self.identity) = identity.to_owned();
    }

    pub fn calls(&self) -> Vec<Vec<String>> {
        lock(&self.calls).clone()
    }
}

impl SshLink for FakeSshLink {
    fn host_identity(&self) -> Result<String> {
        Ok(lock(&self.identity).clone())
    }

    fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn latency_ms(&self) -> Option<u64> {
        self.alive().then_some(18)
    }

    fn exec(&self, argv: &[&str]) -> Result<Output> {
        lock(&self.calls).push(argv.iter().map(|s| (*s).to_owned()).collect());
        let stdout = if argv.get(2) == Some(&"list") {
            lock(&self.simctl_json).clone().into_bytes()
        } else {
            Vec::new()
        };
        Ok(Output {
            status: Some(0),
            stdout,
            stderr: Vec::new(),
        })
    }
}
