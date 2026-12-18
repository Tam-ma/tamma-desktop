//! D11-1 (`TAM-80`): dual-mode persistent browser profiles, the isolated Reading Room, the
//! `preview_*` session broker and the external CDP / extension / WebDriver bridge.

pub mod backend;
pub mod broker;
pub mod cdp;
pub mod external;
#[cfg(feature = "test-fixtures")]
pub mod fake;
pub mod headless;
pub mod profile;
pub mod visual_audit;

pub use backend::{
    Appearance, BackendCapabilities, BackendKind, BrowserBackend, OriginSecret, PreviewOp,
    ScreenshotCapture, ScreenshotInfo, SettleStatus, UnattachedBackend, Viewport,
};
pub use broker::{BrowserBroker, BrowserCounts, OpenSession, ReaderSession, SessionView};
pub use external::{AttachGrant, AttachRequest, ExternalBrowser};
#[cfg(feature = "test-fixtures")]
pub use fake::FakeBrowserBackend;
pub use headless::{find_chromium_binary, headless_launch_args, HeadlessChromiumBackend};
pub use profile::{ProfileHandle, ProfileKind, ProfileRegistry};
pub use visual_audit::{
    parse_page_audit, BrokenImage, BrokenLink, ContrastIssue, LayoutIssue, PageVisualAudit,
    VISUAL_AUDIT_SCRIPT,
};
