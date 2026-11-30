//! D11-2 (`TAM-81`): embedded iOS and Android device sessions.

pub mod backend;
pub mod broker;
#[cfg(feature = "test-fixtures")]
pub mod fake;
pub mod frames;
pub mod platforms;

pub use backend::{
    CaptureState, DeviceBackend, DeviceCapabilities, DeviceDescriptor, DeviceSignal, Platform,
    UiElement,
};
pub use broker::{DeviceBroker, DeviceCounts, DevicePin, PanePoint, Target};
#[cfg(feature = "test-fixtures")]
pub use fake::{FakeDeviceBackend, FakeInput, FakeSshLink};
pub use frames::{Frame, FrameMeta, FrameReport, Geometry, LatestFrameQueue, Orientation};
pub use platforms::{AdbBackend, RemoteMacBackend, SimctlBackend, SshLink, SystemSshLink};
