//! D11-1 (`TAM-80`): dual-mode persistent browser profiles, the isolated Reading Room, the
//! `preview_*` session broker and the external CDP / extension / WebDriver bridge.

pub mod backend;
pub mod broker;
pub mod external;
#[cfg(feature = "test-fixtures")]
pub mod fake;
pub mod profile;

pub use backend::{
    Appearance, BackendCapabilities, BackendKind, BrowserBackend, PreviewOp, UnattachedBackend,
    Viewport,
};
pub use broker::{BrowserBroker, BrowserCounts, OpenSession, ReaderSession, SessionView};
pub use external::{AttachGrant, AttachRequest, ExternalBrowser};
#[cfg(feature = "test-fixtures")]
pub use fake::FakeBrowserBackend;
pub use profile::{ProfileHandle, ProfileKind, ProfileRegistry};
